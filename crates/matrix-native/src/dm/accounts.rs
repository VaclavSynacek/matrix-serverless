use super::*;
use ruma_common::{RoomId, UserId};

async fn public_profile(app: &App, headers: &HeaderMap, user_id: &str) -> Result<Value> {
    app.auth(headers).await?;
    let id = UserId::parse(user_id).map_err(|_| invalid())?;
    let missing = || Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","No such user");
    if id.server_name().as_str() != app.server { return Err(missing()); }
    let user = id.localpart();
    let display_name = if app.managed_users {
        let row = app.read("roster",user).await?.ok_or_else(missing)?;
        text(&row,"display_name").ok_or_else(unavailable)?.to_owned()
    } else {
        match user { "alice" => "Alice", "bob" => "Bob", _ => return Err(missing()) }.to_owned()
    };
    Ok(json!({"displayname":display_name}))
}

pub(super) async fn profile(State(app): State<Arc<App>>, headers: HeaderMap, Path(user): Path<String>) -> Result<Json<Value>> {
    Ok(Json(public_profile(&app,&headers,&user).await?))
}

pub(super) async fn display_name(State(app): State<Arc<App>>, headers: HeaderMap, Path(user): Path<String>) -> Result<Json<Value>> {
    profile(State(app),headers,Path(user)).await
}

#[derive(Deserialize)]
pub(super) struct DirectorySearch { search_term: String, limit: Option<usize> }

pub(super) async fn directory_search(State(app): State<Arc<App>>,headers: HeaderMap,Json(query): Json<DirectorySearch>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let term = query.search_term.trim();
    if term.len()>255 || term.chars().any(char::is_control) { return Err(invalid()); }
    if term.is_empty() { return Ok(Json(json!({"results":[],"limited":false}))); }
    let term = term.to_lowercase();
    let limit = query.limit.unwrap_or(10).min(50);
    // On a closed, operator-managed family server the local roster is the
    // directory. No credentials, devices or remote profiles are consulted.
    let (entries,incomplete) = if app.managed_users {
        let page = app.db().await.query().table_name(&app.table).consistent_read(true).limit(128)
            .key_condition_expression("pk = :roster").expression_attribute_values(":roster",string("roster"))
            .send().await.map_err(|_|unavailable())?;
        let incomplete = page.last_evaluated_key().is_some_and(|key|!key.is_empty());
        let entries = page.items().iter().map(|row|Ok((text(row,"sk").ok_or_else(unavailable)?.to_owned(),
            text(row,"display_name").ok_or_else(unavailable)?.to_owned()))).collect::<Result<Vec<_>>>()?;
        (entries,incomplete)
    } else { (vec![("alice".to_owned(),"Alice".to_owned()),("bob".to_owned(),"Bob".to_owned())],false) };
    let mut matches = entries.into_iter().filter_map(|(user,name)| {
        if user==session.user { return None; }
        let id = app.user_id(&user);
        let name_lower = name.to_lowercase();
        let score = if id==term || user==term || name_lower==term {0}
            else if user.starts_with(&term) || name_lower.starts_with(&term) {1}
            else if id.contains(&term) || name_lower.contains(&term) {2}
            else { return None; };
        Some((score,id,name))
    }).collect::<Vec<_>>();
    matches.sort_unstable();
    let limited = incomplete || matches.len()>limit;
    let results = matches.into_iter().take(limit).map(|(_,id,name)|json!({"user_id":id,"display_name":name})).collect::<Vec<_>>();
    app.auth(&headers).await?;
    Ok(Json(json!({"results":results,"limited":limited})))
}

pub(super) async fn capabilities(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    app.auth(&headers).await?;
    Ok(Json(json!({"capabilities":{
        "m.room_versions":{"default":rooms::ROOM_VERSION,"available":{(rooms::ROOM_VERSION):"stable"}},
        "m.change_password":{"enabled":app.managed_users},
        "m.set_displayname":{"enabled":false},
        "m.set_avatar_url":{"enabled":false},
        "m.3pid_changes":{"enabled":false}
    }})))
}

pub(super) async fn discovery(State(app): State<Arc<App>>) -> Result<Json<Value>> {
    let name = ruma_common::ServerName::parse(&app.server).map_err(|_|unavailable())?;
    let base = if cfg!(debug_assertions) && app.server=="localhost" && app.experimental_rooms
        && std::env::var("MATRIX_TEST_ADVERTISE_SLIDING_SYNC").is_ok_and(|v|v=="true") {
        "http://10.0.2.2:31988".to_owned()
    } else { format!("https://{name}") };
    Ok(Json(json!({"m.homeserver":{"base_url":base}})))
}

pub(super) fn default_push_rules(app: &App,session: &Session) -> Result<Value> {
    let id = UserId::parse(app.user_id(&session.user)).map_err(|_|unavailable())?;
    let rules = ruma_common::push::Ruleset::server_default(&id);
    Ok(json!({"global":rules}))
}

pub(super) async fn push_rules(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let data = account_data::snapshot(&app,&session.user).await?;
    Ok(Json(match data.push_rules() {
        Some(rules) => rules.clone(),
        None => default_push_rules(&app,&session)?,
    }))
}

// Only per-room notify and mute are writable for now. Do not accept arbitrary
// rule kinds or conditions until the delivery worker can evaluate them.
async fn change_room_rule(app: &App, headers: &HeaderMap, kind: &str, room: &str, body: Option<&Value>) -> Result<Json<Value>> {
    let session = app.auth(headers).await?;
    let room = RoomId::parse(room).map_err(|_|invalid())?;
    let conditions = json!([{"kind":"event_match","key":"room_id","pattern":room.as_str()}]);
    if let Some(body) = body {
        let actions = &body["actions"];
        let mute = actions==&json!([]) || actions==&json!(["dont_notify"]);
        let fields = body.as_object().ok_or_else(invalid)?;
        let valid = match kind {
            "room" => fields.len()==1 && (mute || actions==&json!(["notify"])),
            "override" => fields.len()==2 && mute && body["conditions"]==conditions,
            _ => false,
        };
        if !valid { return Err(invalid()); }
    }
    rooms::authorized_partition(app,&session,room.as_str()).await?;
    let user = app.user_id(&session.user);
    account_data::change(app,headers,&user,None,"m.push_rules",|prior| {
        let mut rules = match prior { Some(value) => value.clone(), None => default_push_rules(app,&session)? };
        let global = rules["global"].as_object_mut().ok_or_else(unavailable)?;
        let entries = global.entry(kind).or_insert_with(||json!([])).as_array_mut().ok_or_else(unavailable)?;
        let existing = entries.iter().position(|rule| rule["rule_id"].as_str()==Some(room.as_str()));
        match body {
            Some(body) => {
                let mut rule = json!({"rule_id":room.as_str(),"default":false,"enabled":true,"actions":body["actions"]});
                if kind=="override" { rule["conditions"] = conditions.clone(); }
                if let Some(index) = existing { entries[index] = rule; }
                else if kind=="override" {
                    // Keep the global master rule first, then apply room mutes
                    // before default mention and invite rules.
                    let index = usize::from(entries.first().is_some_and(|entry|entry["rule_id"]==".m.rule.master"));
                    entries.insert(index,rule);
                } else { entries.push(rule); }
            },
            None => {
                let index = existing.ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","No such room push rule"))?;
                entries.remove(index);
            },
        }
        Ok(rules)
    }).await
}

#[derive(Deserialize)]
pub(super) struct RuleOrder { before: Option<String>, after: Option<String> }

impl RuleOrder {
    fn check(&self) -> Result<()> {
        if self.before.is_some() || self.after.is_some() { return Err(invalid()); }
        Ok(())
    }
}

pub(super) async fn set_room_rule(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>, Query(order): Query<RuleOrder>, Json(body): Json<Value>) -> Result<Json<Value>> {
    order.check()?;
    change_room_rule(&app,&headers,"room",&room,Some(&body)).await
}

pub(super) async fn delete_room_rule(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>) -> Result<Json<Value>> {
    change_room_rule(&app,&headers,"room",&room,None).await
}

pub(super) async fn set_room_override(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>, Query(order): Query<RuleOrder>, Json(body): Json<Value>) -> Result<Json<Value>> {
    order.check()?;
    change_room_rule(&app,&headers,"override",&room,Some(&body)).await
}

pub(super) async fn delete_room_override(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>) -> Result<Json<Value>> {
    change_room_rule(&app,&headers,"override",&room,None).await
}

pub(super) async fn joined_rooms(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let mut rooms = if app.fixture_member(&session.user) {
        vec![RoomId::parse(app.room_id()).map_err(|_| unavailable())?]
    } else { vec![] };
    rooms.extend(rooms::list(&app,&session.user).await?.into_iter().filter_map(|(id,status)| (status == "join").then_some(id)));
    Ok(Json(json!({"joined_rooms":rooms})))
}

fn device_response(row: &Item) -> Result<Value> {
    let id = text(row,"sk").ok_or_else(unavailable)?;
    Ok(json!({"device_id":id,"display_name":text(row,"display_name"),"last_seen_ts":integer(row,"last_seen_ts")}))
}

pub(super) async fn devices(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let mut devices = Vec::new();
    let mut next = None;
    loop {
        let page = app.db().await.query().table_name(&app.table).consistent_read(true)
            .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(format!("devices#{}",session.user)))
            .filter_expression("attribute_not_exists(revoked_at)").set_exclusive_start_key(next).send().await.map_err(|_|unavailable())?;
        for row in page.items() { devices.push(device_response(row)?); }
        if devices.len()>64 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many active devices")); }
        next = page.last_evaluated_key.filter(|key|!key.is_empty());
        if next.is_none() { break; }
    }
    Ok(Json(json!({"devices":devices})))
}

pub(super) async fn device(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if id.is_empty() || id.len()>64 { return Err(invalid()); }
    let row = app.read(&format!("devices#{}",session.user),&id).await?.filter(|row|!row.contains_key("revoked_at")).ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Device not found"))?;
    Ok(Json(device_response(&row)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceUpdate { display_name: Option<String> }

pub(super) async fn update_device(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>,Json(body): Json<DeviceUpdate>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if id.is_empty() || id.len()>64 || body.display_name.as_ref().is_some_and(|name|name.len()>255 || name.chars().any(char::is_control)) {
        return Err(invalid());
    }
    let partition = format!("devices#{}",session.user);
    let missing = || Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Device not found");
    let Some(name) = body.display_name else {
        app.read(&partition,&id).await?.filter(|row|!row.contains_key("revoked_at")).ok_or_else(missing)?;
        return Ok(Json(json!({})));
    };
    let update = Update::builder().table_name(&app.table).set_key(Some(key(&partition,&id)))
        .condition_expression("attribute_exists(pk) AND attribute_not_exists(revoked_at)").update_expression("SET display_name = :name")
        .expression_attribute_values(":name",string(&name)).build().map_err(|_|unavailable())?;
    let wake = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
        .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
    for attempt in 0..6 {
        let row = app.read(&partition,&id).await?.filter(|row|!row.contains_key("revoked_at")).ok_or_else(missing)?;
        if text(&row,"display_name")==Some(&name) { return Ok(Json(json!({}))); }
        if app.db().await.transact_write_items()
            .transact_items(TransactWriteItem::builder().update(update.clone()).build())
            .transact_items(TransactWriteItem::builder().update(wake.clone()).build()).send().await.is_ok() {
            return Ok(Json(json!({})));
        }
        app.auth(&headers).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

#[derive(Deserialize)]
pub(super) struct DeleteDevice { auth: Option<password::PasswordStage> }

pub(super) async fn delete_device(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>,body: axum::body::Bytes) -> Result<Response> {
    let stage = if body.is_empty() { None } else { serde_json::from_slice::<DeleteDevice>(&body).map_err(|_|invalid())?.auth };
    revoke_devices(&app,&headers,vec![id],stage,true).await
}

#[derive(Deserialize)]
pub(super) struct DeleteDevices { devices: Vec<String>, auth: Option<password::PasswordStage> }

pub(super) async fn delete_devices(State(app): State<Arc<App>>,headers: HeaderMap,Json(body): Json<DeleteDevices>) -> Result<Response> {
    revoke_devices(&app,&headers,body.devices,body.auth,false).await
}

async fn revoke_devices(app: &App,headers: &HeaderMap,mut ids: Vec<String>,stage: Option<password::PasswordStage>,single: bool) -> Result<Response> {
    let session = app.auth(headers).await?;
    if !app.managed_users { return Err(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Device revocation requires a managed account")); }
    if ids.is_empty() || ids.len()>64 || ids.iter().any(|id|id.is_empty() || id.len()>64 || !id.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-' || b==b'_')) { return Err(invalid()); }
    ids.sort_unstable(); ids.dedup();
    let pk = format!("devices#{}",session.user);
    if single {
        let row = app.read(&pk,&ids[0]).await?.ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Device not found"))?;
        if row.contains_key("revoked_at") { return Ok(Json(json!({})).into_response()); }
    }
    let credential = app.credential(&session.user).await?.ok_or_else(unknown_token)?;
    let hash = text(&credential,"password_hash").ok_or_else(unavailable)?;
    let scope = if single { format!("delete-device:{}:{}",ids[0],digest(hash)) } else {
        let targets = serde_json::to_string(&ids).map_err(|_|unavailable())?;
        format!("delete-devices:{}:{}",digest(&targets),digest(hash))
    };
    let Some(stage) = stage else { return Ok(password::challenge(&session,&scope,None)); };
    if !password::verify_stage(app,&session,&scope,stage,hash.to_owned()).await? {
        return Ok(password::challenge(&session,&scope,Some("M_FORBIDDEN")));
    }
    let wake = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
        .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
    let generation = text(&credential,"activation").ok_or_else(unavailable)?;
    let check = |pk| aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table).set_key(Some(key(pk,&session.user)))
        .expression_attribute_values(":generation",string(generation));
    let roster = check("roster").condition_expression("activation = :generation").build().map_err(|_|unavailable())?;
    let verifier = check("credential").condition_expression("activation = :generation AND #epoch = :epoch AND password_hash = :hash")
        .expression_attribute_names("#epoch","epoch").expression_attribute_values(":epoch",string(session.epoch.as_deref().ok_or_else(unknown_token)?))
        .expression_attribute_values(":hash",string(hash)).build().map_err(|_|unavailable())?;
    let base = [TransactWriteItem::builder().condition_check(roster).build(),TransactWriteItem::builder().condition_check(verifier).build(),
        TransactWriteItem::builder().update(wake).build()];
    for attempt in 0..6 {
        app.auth(headers).await?;
        let mut actions = base.to_vec();
        let mut revokes_caller = false;
        for id in &ids {
            if !app.read(&pk,id).await?.is_some_and(|row|!row.contains_key("revoked_at")) { continue; }
            let revoke = Update::builder().table_name(&app.table).set_key(Some(key(&pk,id)))
                .condition_expression("attribute_exists(pk) AND attribute_not_exists(revoked_at)")
                .update_expression("SET revoked_at = :now REMOVE display_name,last_seen_ts")
                .expression_attribute_values(":now",number(now_ms())).build().map_err(|_|unavailable())?;
            revokes_caller |= id==&session.device;
            actions.push(TransactWriteItem::builder().update(revoke).build());
        }
        if actions.len()==base.len() { return Ok(Json(json!({})).into_response()); }
        if !revokes_caller {
            let caller = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table)
                .set_key(Some(key(&pk,&session.device))).condition_expression("attribute_not_exists(revoked_at)")
                .build().map_err(|_|unavailable())?;
            actions.push(TransactWriteItem::builder().condition_check(caller).build());
        }
        if app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.is_ok() {
            return Ok(Json(json!({})).into_response());
        }
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

pub(super) async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    app.db().await.delete_item().table_name(&app.table).set_key(Some(key("session",&session.id)))
        .send().await.map_err(|_| unavailable())?;
    Ok(Json(json!({})))
}

pub(super) async fn logout_all(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let previous = session.epoch.ok_or(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Logout all requires a managed account"))?;
    let next = random()?;
    let result = app.db().await.update_item().table_name(&app.table).set_key(Some(key("credential",&session.user)))
        .condition_expression("#epoch = :old").update_expression("SET #epoch = :next")
        .expression_attribute_names("#epoch","epoch").expression_attribute_values(":old",string(previous))
        .expression_attribute_values(":next",string(next)).send().await;
    match result {
        Ok(_) => Ok(Json(json!({}))),
        Err(err) if err.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Err(unknown_token()),
        Err(_) => Err(unavailable()),
    }
}
