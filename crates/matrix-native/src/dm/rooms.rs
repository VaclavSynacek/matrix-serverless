//! Experimental non-federated rooms. Membership and discovery only.
use super::*;
use aws_sdk_dynamodb::types::ConditionCheck;
use futures_util::{StreamExt,TryStreamExt,stream};
use ruma_common::{OwnedRoomId, RoomId, UserId};
use std::collections::BTreeMap;

const MEMBERSHIP_PAGE_SIZE: i32 = 24;
pub(super) const ROOM_VERSION: &str = "6";
const INVITE_LIMIT: usize = 9; // creator plus nine invitees

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    name: Option<String>,
    topic: Option<String>,
    visibility: Option<String>,
    preset: Option<String>,
    room_version: Option<String>,
    creation_content: Option<Value>,
    power_level_content_override: Option<Value>,
    #[serde(default)] initial_state: Vec<InitialState>,
    #[serde(default)] invite: Vec<String>,
    #[serde(default)] is_direct: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitialState {
    #[serde(rename="type")] kind: String,
    #[serde(default)] state_key: String,
    content: Value,
}

impl Create {
    fn initial_metadata(&self) -> Result<BTreeMap<String,Value>> {
        if self.room_version.as_deref().is_some_and(|version|version!=ROOM_VERSION) {
            return Err(Error(StatusCode::BAD_REQUEST,"M_UNSUPPORTED_ROOM_VERSION","Only local room version 6 is available"));
        }
        if self.creation_content.as_ref().is_some_and(|content|!content.as_object().is_some_and(|fields|
            fields.is_empty() || fields.len()==1 && fields.get("m.federate")==Some(&Value::Bool(false)))) { return Err(invalid()); }
        if self.initial_state.len()>5 { return Err(invalid()); }
        if let Some(override_) = &self.power_level_content_override {
            // Element X declares call membership power levels even for a DM.
            // Accept only this known shape, not arbitrary authority changes.
            let fields = override_.as_object().ok_or_else(invalid)?;
            let events = override_["events"].as_object().ok_or_else(invalid)?;
            if fields.len()!=2 || override_["invite"]!=50 || events.is_empty() || events.iter().any(|(event,level)|
                !matches!(event.as_str(),"org.matrix.msc3401.call.member" | "m.call.member") || level!=0) { return Err(invalid()); }
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut metadata = BTreeMap::new();
        for event in &self.initial_state {
            if !event.state_key.is_empty() || !seen.insert(event.kind.as_str()) { return Err(invalid()); }
            match event.kind.as_str() {
                "m.room.encryption" if event.content==json!({"algorithm":"m.megolm.v1.aes-sha2"}) => {},
                "m.room.join_rules" if event.content==json!({"join_rule":"invite"}) => {},
                "m.room.history_visibility" if event.content==json!({"history_visibility":"shared"})
                    || (self.is_direct && self.invite.len()==1 && event.content==json!({"history_visibility":"invited"})) => {
                    metadata.insert(event.kind.clone(),event.content.clone());
                },
                // Element sets can_join on private DMs. This room-state flag
                // does not create guest accounts or bypass our invite-only join.
                "m.room.guest_access" if event.content==json!({"guest_access":"forbidden"})
                    || event.content==json!({"guest_access":"can_join"}) => {
                    metadata.insert(event.kind.clone(),event.content.clone());
                },
                "m.room.avatar" if room_avatar_valid(&event.content) => {
                    metadata.insert(event.kind.clone(),event.content.clone());
                },
                _ => return Err(invalid()),
            }
        }
        Ok(metadata)
    }
}

#[derive(Deserialize)]
struct Room {
    creator: String,
    name: Option<String>,
    topic: Option<String>,
    #[serde(default)] is_direct: bool,
    #[serde(default)] created_at: u64,
    #[serde(default)] metadata_events: BTreeMap<String,Value>,
}

fn local_user<'a>(app: &App, id: &'a UserId) -> Result<&'a str> {
    if id.server_name().as_str() != app.server { return Err(invalid()); }
    Ok(id.localpart())
}
fn user_partition(user: &str) -> String { format!("rooms#{user}") }
fn room_partition(room: &RoomId) -> String { format!("private#{room}") }
fn not_found() -> Error { Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Room not found") }

async fn roster_check(app: &App, user: &str) -> Result<TransactWriteItem> {
    let roster = app.read("roster",user).await?.ok_or_else(forbidden)?;
    let activation = text(&roster,"activation").ok_or_else(unavailable)?;
    let check = ConditionCheck::builder().table_name(&app.table).set_key(Some(key("roster",user)))
        .condition_expression("activation = :generation").expression_attribute_values(":generation",string(activation))
        .build().map_err(|_| unavailable())?;
    Ok(TransactWriteItem::builder().condition_check(check).build())
}

fn insert(app: &App, row: Item) -> Result<TransactWriteItem> {
    let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_| unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

fn reserve_slot(app: &App, partition: &str, limit: usize) -> Result<TransactWriteItem> {
    let update = Update::builder().table_name(&app.table).set_key(Some(key(partition,"#count")))
        .update_expression("ADD room_count :one").condition_expression("attribute_not_exists(room_count) OR room_count < :cap")
        .expression_attribute_values(":one",number(1)).expression_attribute_values(":cap",number(limit as u64))
        .build().map_err(|_| unavailable())?;
    Ok(TransactWriteItem::builder().update(update).build())
}

fn reverse_partition(room: &RoomId) -> String { format!("room-members#{room}") }

fn reverse_membership(user: &str, room: &RoomId, status: &str, sender: &str) -> Item {
    let mut row = key(&reverse_partition(room),user);
    row.insert("membership".into(),string(status));
    row.insert("sender".into(),string(sender));
    row
}

fn state_history_key(kind: &str,state_key: &str,seq: u64) -> String {
    format!("state-history#{}#{}#{seq:020}",digest(kind),digest(state_key))
}

fn index_state(app: &App,pk: &str,seq: u64,event: &Value) -> Result<TransactWriteItem> {
    let kind = event["type"].as_str().ok_or_else(unavailable)?;
    let state_key = event["state_key"].as_str().ok_or_else(unavailable)?;
    let mut row = key(pk,&state_history_key(kind,state_key,seq));
    row.insert("json".into(),string(event.to_string()));
    insert(app,row)
}

pub(super) async fn append_events(app: &App,room: &RoomId,entries: Vec<Value>,actions: &mut Vec<TransactWriteItem>) -> Result<()> {
    let pk = room_partition(room);
    let old = app.head(&pk).await?;
    let next = old.checked_add(entries.len() as u64).ok_or_else(unavailable)?;
    let update = Update::builder().table_name(&app.table).set_key(Some(key(&pk,"head")))
        .update_expression("SET seq = :next").expression_attribute_values(":next",number(next));
    let update = if old == 0 { update.condition_expression("attribute_not_exists(pk)") } else {
        update.condition_expression("seq = :old").expression_attribute_values(":old",number(old))
    }.build().map_err(|_|unavailable())?;
    actions.push(TransactWriteItem::builder().update(update).build());
    for (index,event) in entries.into_iter().enumerate() {
        let seq = old+index as u64+1;
        let id = event["event_id"].as_str().ok_or_else(unavailable)?;
        actions.push(receipts::index_action(app,&pk,id,seq)?);
        actions.push(timestamp::index(app,&pk,seq,&event)?);
        if event.get("state_key").is_some() { actions.push(index_state(app,&pk,seq,&event)?); }
        let mut row = key(&pk,&event_key(seq));
        row.insert("json".into(),string(event.to_string()));
        actions.push(insert(app,row)?);
    }
    Ok(())
}

fn membership(user: &str, room: &RoomId, status: &str) -> Item {
    let mut row = key(&user_partition(user),room.as_str());
    row.insert("membership".into(),string(status));
    row
}

pub(super) async fn room_name(app: &App,id: &RoomId) -> Result<Option<String>> {
    Ok(read_room(app,id).await?.name.filter(|name|!name.is_empty()))
}

pub(super) async fn created_at(app: &App,id: &RoomId) -> Result<u64> { Ok(read_room(app,id).await?.created_at) }

async fn read_room(app: &App, id: &RoomId) -> Result<Room> {
    let row = app.read(&room_partition(id),"state").await?.ok_or_else(not_found)?;
    serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())
}

pub(super) async fn create(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Create>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if body.visibility.as_deref().is_some_and(|v| v != "private") || body.preset.as_deref().is_some_and(|p| !matches!(p,"private_chat" | "trusted_private_chat"))
        || body.invite.len() > INVITE_LIMIT || body.name.as_ref().is_some_and(|s|s.len()>255) || body.topic.as_ref().is_some_and(|s|s.len()>1024) { return Err(invalid()); }
    let initial = body.initial_metadata()?;
    let room = RoomId::parse(format!("!{}:{}",random()?,app.server)).map_err(|_| unavailable())?;
    let mut actions = vec![roster_check(&app,&session.user).await?, insert(&app,membership(&session.user,&room,"join"))?,
        insert(&app,reverse_membership(&session.user,&room,"join",&session.user))?];
    let created_at = now_ms();
    let mut history = vec![member_event(&app,&room,&session.user,created_at,&reverse_membership(&session.user,&room,"join",&session.user))?];
    let mut invitees = std::collections::BTreeSet::new();
    for id in &body.invite {
        let id = UserId::parse(id.as_str()).map_err(|_|invalid())?;
        let user = local_user(&app,&id)?.to_owned();
        if user == session.user {
            if initial.get("m.room.history_visibility").is_some_and(|v|v["history_visibility"]=="invited") { return Err(invalid()); }
            continue;
        }
        if !invitees.insert(user.clone()) { continue; }
        actions.push(roster_check(&app,&user).await?);
        actions.push(insert(&app,membership(&user,&room,"invite"))?);
        let row = reverse_membership(&user,&room,"invite",&session.user);
        history.push(member_event(&app,&room,&user,created_at,&row)?);
        actions.push(insert(&app,row)?);
    }
    let mut count = key(&reverse_partition(&room),"#count");
    count.insert("room_count".into(),number((1+invitees.len()) as u64));
    actions.push(insert(&app,count)?);
    let pk = room_partition(&room);
    let creator = app.user_id(&session.user);
    let mut metadata = BTreeMap::new();
    for mut event in fixed_state(&creator,body.name.as_deref(),body.topic.as_deref()) {
        let power_levels = event["type"]=="m.room.power_levels";
        let delegated = power_levels && body.preset.as_deref()==Some("trusted_private_chat");
        if power_levels {
            if let Some(override_) = &body.power_level_content_override { event["content"]["events"] = override_["events"].clone(); }
        }
        if delegated {
            for user in &invitees { event["content"]["users"][app.user_id(user)] = json!(100); }
        }
        decorate_state(&room,created_at,&mut event);
        actions.push(index_state(&app,&pk,0,&event)?);
        if power_levels && (delegated || body.power_level_content_override.is_some()) { metadata.insert("m.room.power_levels".to_owned(),event); }
    }
    for (kind,content) in initial {
        let mut event = json!({"type":kind,"state_key":"","sender":creator,"content":content});
        decorate_state(&room,created_at,&mut event);
        actions.push(index_state(&app,&pk,0,&event)?);
        metadata.insert(kind,event);
    }
    let mut state = key(&pk,"state");
    state.insert("history_indexed".into(),Av::Bool(true));
    state.insert(timestamp::INDEX_VERSION.into(),Av::Bool(true));
    let data = json!({"creator":session.user,"name":body.name,"topic":body.topic,"is_direct":body.is_direct,"created_at":created_at,"metadata_events":metadata});
    state.insert("json".into(),string(data.to_string()));
    actions.push(insert(&app,state)?);
    append_events(&app,&room,history,&mut actions).await?;
    app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.map_err(|_|unavailable())?;
    Ok(Json(json!({"room_id":room})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Invite { user_id: String }

fn power(app: &App,state: &Room,user: &str) -> i64 {
    match state.metadata_events.get("m.room.power_levels") {
        None if state.creator == user => 100,
        Some(event) => event["content"]["users"][app.user_id(user)].as_i64().unwrap_or(0),
        _ => 0,
    }
}

fn authority(app: &App,room: &RoomId,actor: &str,row: &Item,action: &str, target: Option<&str>) -> Result<TransactWriteItem> {
    let original = text(row,"json").ok_or_else(unavailable)?;
    let state: Room = serde_json::from_str(original).map_err(|_|unavailable())?;
    let level = power(app,&state,actor);
    if target.is_some_and(|user|power(app,&state,user)>=level) { return Err(forbidden()); }
    let minimum = if action == "invite" || action == "moderate" { 50 } else { 100 };
    if level < minimum { return Err(forbidden()); }
    unchanged_state(app,&room_partition(room),original)
}

fn unchanged_state(app: &App,pk: &str,original: &str) -> Result<TransactWriteItem> {
    let check = ConditionCheck::builder().table_name(&app.table).set_key(Some(key(pk,"state")))
        .condition_expression("#data = :expected").expression_attribute_names("#data","json")
        .expression_attribute_values(":expected",string(original)).build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().condition_check(check).build())
}

pub(super) async fn can_redact(app: &App,pk: &str,user: &str,own_event: bool) -> Result<TransactWriteItem> {
    let row = app.read(pk,"state").await?.ok_or_else(not_found)?;
    let original = text(&row,"json").ok_or_else(unavailable)?;
    let state: Room = serde_json::from_str(original).map_err(|_|unavailable())?;
    let level = power(app,&state,user);
    let minimum = state.metadata_events.get("m.room.power_levels")
        .and_then(|event|event["content"]["events_default"].as_i64()).unwrap_or(0);
    if level<minimum || (!own_event && level<50) { return Err(forbidden()); }
    unchanged_state(app,pk,original)
}

pub(super) async fn can_send(app: &App,pk: &str,user: &str) -> Result<TransactWriteItem> {
    let row = app.read(pk,"state").await?.ok_or_else(not_found)?;
    let original = text(&row,"json").ok_or_else(unavailable)?;
    let state: Room = serde_json::from_str(original).map_err(|_|unavailable())?;
    let minimum = state.metadata_events.get("m.room.power_levels")
        .and_then(|event|event["content"]["events_default"].as_i64()).unwrap_or(0);
    if power(app,&state,user)<minimum { return Err(forbidden()); }
    unchanged_state(app,pk,original)
}

pub(super) async fn invite(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, Json(body): Json<Invite>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_| invalid())?;
    if !app.read(&user_partition(&session.user),room.as_str()).await?.is_some_and(|row| text(&row,"membership") == Some("join")) { return Err(forbidden()); }
    let state = app.read(&room_partition(&room),"state").await?.ok_or_else(not_found)?;
    let permission = authority(&app,&room,&session.user,&state,"invite",None)?;
    let room_state: Room = serde_json::from_str(text(&state,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())?;
    let fixed_invite = room_state.metadata_events.get("m.room.history_visibility")
        .is_some_and(|event|event["content"]["history_visibility"]=="invited");
    let id = UserId::parse(body.user_id).map_err(|_| invalid())?;
    let user = local_user(&app,&id)?;
    let check = roster_check(&app,user).await?;
    if let Some(row) = app.read(&user_partition(user),room.as_str()).await? {
        match text(&row,"membership") {
            Some("invite") => return Ok(Json(json!({}))),
            Some("join") => return Err(forbidden()),
            Some("leave") if !fixed_invite => {
                transition(&app,&session,&room,user,"leave","invite",None,true).await?;
                return Ok(Json(json!({})));
            },
            _ => return Err(forbidden()),
        }
    }
    // In invited-history DMs the only invitation is written at creation,
    // before any messages. Until history gaps are filtered on every read
    // path, do not admit or re-invite anyone to these rooms later.
    if fixed_invite { return Err(forbidden()); }
    let mut row = reverse_membership(user,&room,"invite",&session.user);
    let now = now_ms();
    let event_id = format!("${}",random()?);
    row.insert("event_id".into(),string(event_id));
    row.insert("event_ts".into(),number(now));
    let event = member_event(&app,&room,user,now,&row)?;
    let base = vec![check,permission,roster_check(&app,&session.user).await?,membership_check(&app,&room,&session.user)?,
        reserve_slot(&app,&reverse_partition(&room),1+INVITE_LIMIT)?,
        insert(&app,row)?,insert(&app,membership(user,&room,"invite"))?];
    for attempt in 0..6 {
        let mut actions = base.clone();
        append_events(&app,&room,vec![event.clone()],&mut actions).await?;
        match app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await {
            Ok(_) => return Ok(Json(json!({}))),
            Err(error) => {
                use aws_sdk_dynamodb::error::ProvideErrorMetadata;
                let reasons = error.as_service_error().and_then(|e| match e {
                    aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError::TransactionCanceledException(details) => Some(details),
                    _ => None,
                })
                    .map(|e| e.cancellation_reasons().iter().map(|reason|reason.code().unwrap_or("unknown")).collect::<Vec<_>>()).unwrap_or_default();
                eprintln!("room_invite_transaction_failed code={} reasons={reasons:?}",error.code().unwrap_or("transport"));
            }
        }
        match app.read(&user_partition(user),room.as_str()).await?.as_ref().and_then(|row|text(row,"membership")) {
            Some("invite") => return Ok(Json(json!({}))),
            Some(_) => return Err(forbidden()),
            None => {
                // Keep the transaction's capacity check authoritative. Only
                // classify the error after seeing that no invite was committed.
                if app.read(&reverse_partition(&room),"#count").await?.as_ref()
                    .and_then(|row|integer(row,"room_count")).is_some_and(|count|count>INVITE_LIMIT as u64) {
                    return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Room member capacity reached"));
                }
                tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
            },
        }
    }
    Err(unavailable())
}

pub(super) async fn join(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_| invalid())?;
    let pk = user_partition(&session.user);
    let row = app.read(&pk,room.as_str()).await?.ok_or_else(forbidden)?;
    if text(&row,"membership") == Some("join") { return Ok(Json(json!({"room_id":room}))); }
    if text(&row,"membership") != Some("invite") { return Err(forbidden()); }
    transition(&app,&session,&room,&session.user,"invite","join",None,false).await?;
    Ok(Json(json!({"room_id":room})))
}

pub(super) fn membership_check(app: &App, room: &RoomId, user: &str) -> Result<TransactWriteItem> {
    let check = ConditionCheck::builder().table_name(&app.table).set_key(Some(key(&user_partition(user),room.as_str())))
        .condition_expression("membership = :joined").expression_attribute_values(":joined",string("join"))
        .build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().condition_check(check).build())
}

async fn transition(app: &App, actor: &Session, room: &RoomId, user: &str, old: &str, next: &str, reason: Option<&str>, require_owner: bool) -> Result<()> {
    let pk = user_partition(user);
    let change_id = format!("${}",random()?);
    let timestamp = now_ms();
    let update = |pk: &str, sk: &str| Update::builder().table_name(&app.table).set_key(Some(key(pk,sk)))
        .condition_expression("membership = :old")
        .update_expression(if next=="invite" || next=="join" {
            "SET membership = :next, event_id = :id, event_ts = :ts, sender = :sender, reason = :reason REMOVE forgotten"
        } else { "SET membership = :next, event_id = :id, event_ts = :ts, sender = :sender, reason = :reason" })
        .expression_attribute_values(":old",string(old)).expression_attribute_values(":next",string(next))
        .expression_attribute_values(":id",string(&change_id)).expression_attribute_values(":ts",number(timestamp))
        .expression_attribute_values(":sender",string(&actor.user)).expression_attribute_values(":reason",string(reason.unwrap_or_default()))
        .build().map_err(|_|unavailable());
    let directory = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
        .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
    let mut actions = vec![roster_check(app,&actor.user).await?,TransactWriteItem::builder().update(directory).build(),
        TransactWriteItem::builder().update(update(&pk,room.as_str())?).build(),
        TransactWriteItem::builder().update(update(&reverse_partition(room),user)?).build()];
    if require_owner {
        if actor.user == user { return Err(forbidden()); }
        let state = app.read(&room_partition(room),"state").await?.ok_or_else(not_found)?;
        actions.push(authority(app,room,&actor.user,&state,if next == "invite" { "invite" } else { "moderate" },(next!="invite").then_some(user))?);
        actions.push(membership_check(app,room,&actor.user)?);
    }
    let mut event_row = reverse_membership(user,room,next,&actor.user);
    event_row.insert("event_id".into(),string(&change_id));
    event_row.insert("event_ts".into(),number(timestamp));
    event_row.insert("reason".into(),string(reason.unwrap_or_default()));
    let event = member_event(app,room,user,timestamp,&event_row)?;
    for attempt in 0..6 {
        let mut transaction = actions.clone();
        append_events(app,room,vec![event.clone()],&mut transaction).await?;
        if app.db().await.transact_write_items().set_transact_items(Some(transaction)).send().await.is_ok() { return Ok(()); }
        let current = app.read(&pk,room.as_str()).await?;
        match current.as_ref().and_then(|row|text(row,"membership")) {
            Some(status) if status == next => return Ok(()),
            Some(status) if status == old => tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await,
            _ => return Err(forbidden()),
        }
    }
    Err(unavailable())
}

pub(super) async fn leave(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_|invalid())?;
    let row = app.read(&user_partition(&session.user),room.as_str()).await?.ok_or_else(forbidden)?;
    match text(&row,"membership") {
        Some(old @ ("join" | "invite")) => transition(&app,&session,&room,&session.user,old,"leave",None,false).await?,
        Some("leave") => (),
        _ => return Err(forbidden()),
    }
    Ok(Json(json!({})))
}

pub(super) async fn forget(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_|invalid())?;
    if room.as_str()==app.room_id() && app.fixture_member(&session.user) { return Err(invalid()); }
    let pk = user_partition(&session.user);
    {
        let Some(row) = app.read(&pk,room.as_str()).await? else { return Ok(Json(json!({}))); };
        if !matches!(text(&row,"membership"),Some("leave" | "ban")) { return Err(invalid()); }
        if row.get("forgotten").and_then(|value|value.as_bool().ok())==Some(&true) { return Ok(Json(json!({}))); }
        let write = app.db().await.update_item().table_name(&app.table).set_key(Some(key(&pk,room.as_str())))
            .update_expression("SET forgotten = :yes").expression_attribute_values(":yes",Av::Bool(true))
            .expression_attribute_values(":status",string(text(&row,"membership").ok_or_else(unavailable)?));
        let write = if let Some(id) = text(&row,"event_id") {
            write.condition_expression("membership = :status AND event_id = :id").expression_attribute_values(":id",string(id))
        } else { write.condition_expression("membership = :status AND attribute_not_exists(event_id)") };
        match write.send().await {
            Ok(_) => Ok(Json(json!({}))),
            Err(error) if error.as_service_error().is_some_and(|err|err.is_conditional_check_failed_exception()) => Err(invalid()),
            Err(_) => Err(unavailable()),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Moderate { user_id: String, reason: Option<String> }

async fn moderate(app: &App, headers: &HeaderMap, id: String, body: Moderate, action: &str) -> Result<Json<Value>> {
    let actor = app.auth(headers).await?;
    let room = RoomId::parse(id).map_err(|_|invalid())?;
    if !app.read(&user_partition(&actor.user),room.as_str()).await?.is_some_and(|row|text(&row,"membership")==Some("join")) { return Err(forbidden()); }
    let state = app.read(&room_partition(&room),"state").await?.ok_or_else(not_found)?;
    authority(app,&room,&actor.user,&state,"moderate",None)?;
    let id = UserId::parse(body.user_id).map_err(|_|invalid())?;
    let user = local_user(app,&id)?;
    if user == actor.user || body.reason.as_ref().is_some_and(|reason|reason.len()>512) { return Err(invalid()); }
    let row = app.read(&user_partition(user),room.as_str()).await?.ok_or_else(forbidden)?;
    let old = text(&row,"membership").ok_or_else(unavailable)?;
    let next = match (action,old) {
        ("kick","join" | "invite") | ("unban","ban") => "leave",
        ("ban","join" | "invite" | "leave") => "ban",
        ("ban","ban") => return Ok(Json(json!({}))),
        _ => return Err(forbidden()),
    };
    transition(app,&actor,&room,user,old,next,body.reason.as_deref(),true).await?;
    Ok(Json(json!({})))
}

pub(super) async fn kick(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, Json(body): Json<Moderate>) -> Result<Json<Value>> {
    moderate(&app,&headers,id,body,"kick").await
}
pub(super) async fn ban(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, Json(body): Json<Moderate>) -> Result<Json<Value>> {
    moderate(&app,&headers,id,body,"ban").await
}
pub(super) async fn unban(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, Json(body): Json<Moderate>) -> Result<Json<Value>> {
    moderate(&app,&headers,id,body,"unban").await
}

pub(super) async fn list(app: &App,user: &str) -> Result<Vec<(OwnedRoomId,String)>> {
    Ok(membership_positions(app,user).await?.into_iter().map(|(room,status,_)|(room,status)).collect())
}

pub(super) async fn membership_positions(app: &App, user: &str) -> Result<Vec<(OwnedRoomId,String,Option<String>)>> {
    if !app.experimental_rooms { return Ok(vec![]); }
    let mut rooms = Vec::new();
    let mut cursor=None;
    loop {
        let page = app.db().await.query().table_name(&app.table).consistent_read(true).limit(MEMBERSHIP_PAGE_SIZE).set_exclusive_start_key(cursor)
            .key_condition_expression("pk = :pk AND begins_with(sk,:room)").expression_attribute_values(":pk",string(user_partition(user)))
            .expression_attribute_values(":room",string("!")).send().await.map_err(|_| unavailable())?;
        for row in page.items() {
            if row.get("forgotten").and_then(|value|value.as_bool().ok())==Some(&true) { continue; }
            rooms.push((RoomId::parse(text(row,"sk").ok_or_else(unavailable)?).map_err(|_|unavailable())?,
                text(row,"membership").ok_or_else(unavailable)?.to_owned(),text(row,"event_id").map(str::to_owned)));
        }
        cursor=page.last_evaluated_key.filter(|key| !key.is_empty());
        if cursor.is_none() { break; }
    }
    Ok(rooms)
}

pub(super) async fn authorized_partition(app: &App, session: &Session, room: &str) -> Result<(String,bool)> {
    if room == app.room_id() {
        return if app.fixture_member(&session.user) { Ok((app.room_partition().into(),false)) } else { Err(forbidden()) };
    }
    if !app.experimental_rooms { return Err(forbidden()); }
    let id = RoomId::parse(room).map_err(|_|invalid())?;
    let joined = app.read(&user_partition(&session.user),id.as_str()).await?
        .is_some_and(|row| text(&row,"membership") == Some("join"));
    if !joined { return Err(forbidden()); }
    Ok((room_partition(&id),true))
}

pub(super) fn account_localpart<'a>(app: &App, mxid: &'a UserId) -> Result<&'a str> {
    let user = local_user(app,mxid)?;
    if user.is_empty() || user.len() > 64 || !user.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._=-".contains(&b)) { return Err(invalid()); }
    Ok(user)
}

pub(super) async fn key_peers(app: &App, user: &str) -> Result<std::collections::BTreeSet<String>> {
    crypto_peers(app,user,true).await
}

pub(super) async fn joined_key_peers(app: &App, user: &str) -> Result<std::collections::BTreeSet<String>> {
    crypto_peers(app,user,false).await
}

async fn crypto_peers(app: &App, user: &str, include_invites: bool) -> Result<std::collections::BTreeSet<String>> {
    let mut users = std::collections::BTreeSet::from([user.to_owned()]);
    if app.fixture_member(user) { users.extend(["alice".into(),"bob".into()]); }
    for (room,status) in list(app,user).await? {
        if status!="join" { continue; }
        let rows = membership_rows(app,&room).await?;
        if !rows.iter().any(|row|text(row,"sk")==Some(user) && text(row,"membership")==Some("join")) { continue; }
        let include_invites = include_invites && rows.iter().any(|row|text(row,"membership")==Some("invite"))
            && read_room(app,&room).await?.metadata_events.get("m.room.history_visibility")
                .is_some_and(|event|event["content"]["history_visibility"]=="invited");
        // Only a joined sender can address an invited device in this profile.
        // Room timeline and state access still require the recipient to join.
        for row in &rows {
            let membership = text(row,"membership");
            if membership==Some("join") || (include_invites && membership==Some("invite")) {
                users.insert(text(row,"sk").ok_or_else(unavailable)?.to_owned());
            }
        }
    }
    if app.managed_users {
        let mut active = std::collections::BTreeSet::new();
        for peer in users {
            if peer == user || app.read("roster",&peer).await?.is_some() { active.insert(peer); }
        }
        Ok(active)
    } else { Ok(users) }
}

pub(super) fn key_features(app: &App, user: &str) -> Result<()> {
    if app.fixture_member(user) || app.experimental_rooms { Ok(()) } else { Err(forbidden()) }
}

async fn membership_rows(app: &App, room: &RoomId) -> Result<Vec<Item>> {
    let page = app.db().await.query().table_name(&app.table).consistent_read(true).limit((INVITE_LIMIT+3) as i32)
        .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(reverse_partition(room)))
        .send().await.map_err(|_|unavailable())?;
    if page.last_evaluated_key().is_some() { return Err(unavailable()); }
    Ok(page.items.unwrap_or_default().into_iter().filter(|row|text(row,"membership").is_some()).collect())
}

pub(super) async fn joined_users(app: &App, room: &RoomId) -> Result<Vec<String>> {
    membership_rows(app,room).await?.iter().filter(|row|text(row,"membership")==Some("join"))
        .map(|row|text(row,"sk").map(str::to_owned).ok_or_else(unavailable)).collect()
}

fn member_event(app: &App, room: &RoomId, user: &str, origin: u64, row: &Item) -> Result<Value> {
    let mxid = app.user_id(user);
    let status = text(row,"membership").ok_or_else(unavailable)?;
    let sender = app.user_id(text(row,"sender").unwrap_or(user));
    let mut content = json!({"membership":status});
    if let Some(reason) = text(row,"reason").filter(|value|!value.is_empty()) { content["reason"] = json!(reason); }
    let fallback = format!("${}",digest(&format!("{room}:m.room.member:{mxid}:{status}")));
    Ok(json!({"type":"m.room.member","state_key":mxid,"sender":sender,"content":content,
        "event_id":text(row,"event_id").unwrap_or(&fallback),"origin_server_ts":integer(row,"event_ts").unwrap_or(origin)}))
}

pub(super) async fn members(app: &App, session: &Session, room: &str) -> Result<Vec<Value>> {
    authorized_partition(app,session,room).await?;
    let id = RoomId::parse(room).map_err(|_|invalid())?;
    let origin = read_room(app,&id).await?.created_at;
    membership_rows(app,&id).await?.iter().map(|row| member_event(app,&id,text(row,"sk").ok_or_else(unavailable)?,origin,row)).collect()
}

fn room_avatar_valid(content: &Value) -> bool {
    let Some(fields) = content.as_object() else { return false; };
    let valid_uri = |value: &Value| value.as_str().is_some_and(|uri| uri.len()<=512 && <&ruma_common::MxcUri>::from(uri).validate().is_ok());
    content.to_string().len()<=2048
        && fields.keys().all(|key|matches!(key.as_str(),"url" | "info"))
        && fields.get("url").is_none_or(valid_uri)
        && fields.get("info").is_none_or(|value|value.as_object().is_some_and(|info|
            info.get("thumbnail_url").is_none_or(valid_uri)))
}

async fn validate_pins(app: &App,partition: &str,content: &Value) -> Result<()> {
    let pins = content["pinned"].as_array().filter(|items|items.len()<=20).ok_or_else(invalid)?;
    let mut seen = std::collections::BTreeSet::new();
    for pin in pins {
        let id = pin.as_str().filter(|id|id.len()<=255).ok_or_else(invalid)?;
        ruma_common::EventId::parse(id).map_err(|_|invalid())?;
        if !seen.insert(id) { return Err(invalid()); }
    }
    for id in seen {
        if app.read(partition,&format!("id#{id}")).await?.is_none() {
            return Err(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Pinned event is not indexed in this room"));
        }
    }
    Ok(())
}

pub(super) async fn put_state(State(app): State<Arc<App>>, headers: HeaderMap, Path((room,kind)): Path<(String,String)>, Json(content): Json<Value>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (pk,experimental) = authorized_partition(&app,&session,&room).await?;
    if !experimental { return Err(forbidden()); }
    let room = RoomId::parse(room).map_err(|_|invalid())?;
    let field = match kind.as_str() {
        "m.room.name" | "m.room.topic" => {
            let (field,limit) = if kind=="m.room.name" { ("name",255) } else { ("topic",1024) };
            if !content.get(field).and_then(Value::as_str).is_some_and(|s|s.len()<=limit) { return Err(invalid()); }
            Some(field)
        },
        "m.room.avatar" => {
            if !room_avatar_valid(&content) { return Err(invalid()); }
            None
        },
        "m.room.pinned_events" => {
            if content.as_object().is_none_or(|data|data.len()!=1) { return Err(invalid()); }
            // Check authority before looking up any of the pinned events. The write
            // below independently verifies the current authority transactionally.
            let row = app.read(&pk,"state").await?.ok_or_else(not_found)?;
            authority(&app,&room,&session.user,&row,"state",None)?;
            validate_pins(&app,&pk,&content).await?;
            None
        },
        "m.room.power_levels" => {
            if !content.as_object().is_some_and(|fields|fields.keys().all(|key|matches!(key.as_str(),"users" | "events_default")))
                || content.get("events_default").is_some_and(|value|!value.as_i64().is_some_and(|level|(0..=100).contains(&level))) {
                return Err(invalid());
            }
            let users = content.get("users").and_then(Value::as_object).ok_or_else(invalid)?;
            if users.is_empty() || users.len()>INVITE_LIMIT+1 || !users.values().any(|level|level.as_i64()==Some(100)) { return Err(invalid()); }
            for (id,level) in users {
                let id = UserId::parse(id.as_str()).map_err(|_|invalid())?;
                local_user(&app,&id)?;
                if !level.as_i64().is_some_and(|level|(0..=100).contains(&level)) { return Err(invalid()); }
            }
            None
        },
        _ => return Err(forbidden()),
    };
    if !matches!(kind.as_str(),"m.room.avatar" | "m.room.power_levels") && content.as_object().is_none_or(|data|data.len()!=1) { return Err(invalid()); }
    let event_id = format!("${}",random()?);
    for _ in 0..5 {
        let row = app.read(&pk,"state").await?.ok_or_else(not_found)?;
        let old = text(&row,"json").ok_or_else(unavailable)?;
        let mut state: Value = serde_json::from_str(old).map_err(|_|unavailable())?;
        // The update below compares the same JSON field checked for permission.
        authority(&app,&room,&session.user,&row,"state",None)?;
        let mut grants = Vec::new();
        if kind=="m.room.power_levels" {
            let previous: Room = serde_json::from_str(old).map_err(|_|unavailable())?;
            let actor_level = power(&app,&previous,&session.user);
            let creator = app.user_id(&previous.creator);
            let previous_users = previous.metadata_events.get(&kind).and_then(|event|event["content"]["users"].as_object());
            let joined = joined_users(&app,&room).await?;
            for (id,level) in content["users"].as_object().ok_or_else(unavailable)? {
                let target = UserId::parse(id.as_str()).map_err(|_|unavailable())?;
                let target = local_user(&app,&target)?;
                if power(&app,&previous,target)!=level.as_i64().ok_or_else(unavailable)? {
                    if !joined.iter().any(|user|user==target) { return Err(invalid()); }
                    if target!=session.user { grants.push(membership_check(&app,&room,target)?); }
                }
            }
            let ids = previous_users.into_iter().flat_map(|users|users.keys().map(String::as_str)).chain(std::iter::once(creator.as_str()));
            for id in ids {
                let target = UserId::parse(id).map_err(|_|unavailable())?;
                let localpart = local_user(&app,&target)?;
                let before = power(&app,&previous,localpart);
                let after = content["users"][id].as_i64().unwrap_or(0);
                if localpart!=session.user && before>=actor_level && before!=after { return Err(forbidden()); }
            }
        }
        if let Some(field) = field { state[field] = content[field].clone(); }
        let event = json!({"type":kind,"state_key":"","sender":app.user_id(&session.user),
            "content":content,"event_id":event_id,"origin_server_ts":now_ms()});
        state["metadata_events"][&kind] = event.clone();
        let change = Update::builder().table_name(&app.table).set_key(Some(key(&pk,"state")))
            .condition_expression("#data = :old").update_expression("SET #data = :new")
            .expression_attribute_names("#data","json").expression_attribute_values(":old",string(old))
            .expression_attribute_values(":new",string(state.to_string())).build().map_err(|_|unavailable())?;
        let mut actions = vec![roster_check(&app,&session.user).await?,membership_check(&app,&room,&session.user)?,
            TransactWriteItem::builder().update(change).build()];
        actions.extend(grants);
        append_events(&app,&room,vec![event],&mut actions).await?;
        let result = app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await;
        if result.is_ok() { return Ok(Json(json!({"event_id":event_id}))); }
        authorized_partition(&app,&session,room.as_str()).await?;
    }
    Err(unavailable())
}

fn fixed_state(creator: &str,name: Option<&str>,topic: Option<&str>) -> Vec<Value> {
    let event = |kind: &str,content: Value| json!({"type":kind,"state_key":"","sender":creator,"content":content});
    let mut events = vec![
        event("m.room.create",json!({"creator":creator,"room_version":ROOM_VERSION,"m.federate":false})),
        event("m.room.join_rules",json!({"join_rule":"invite"})),
        event("m.room.power_levels",json!({"users":{(creator):100},"users_default":0,"invite":50,"kick":50,"ban":50})),
        event("m.room.encryption",json!({"algorithm":"m.megolm.v1.aes-sha2"})),
    ];
    if let Some(name) = name { events.push(event("m.room.name",json!({"name":name}))); }
    if let Some(topic) = topic { events.push(event("m.room.topic",json!({"topic":topic}))); }
    events
}

fn decorate_state(room: &RoomId,created_at: u64,event: &mut Value) {
    let signature = format!("{}:{}:{}",room,event["type"],event["state_key"]);
    event["event_id"] = json!(format!("${}",digest(&signature)));
    event["origin_server_ts"] = json!(created_at);
}

pub(super) async fn has_state_history(app: &App,pk: &str) -> Result<bool> {
    let row = app.read(pk,"state").await?.ok_or_else(not_found)?;
    Ok(row.get("history_indexed").and_then(|value|value.as_bool().ok()).copied().unwrap_or(false))
}

async fn state_event_in(app: &App,pk: &str,kind: &str,state_key: &str,first: u64,seq: u64) -> Result<Option<Value>> {
    Ok(versioned_state_event(app,pk,kind,state_key,first,seq).await?.map(|(_,event)|event))
}

async fn versioned_state_event(app: &App,pk: &str,kind: &str,state_key: &str,first: u64,seq: u64) -> Result<Option<(u64,Value)>> {
    let page = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(false).limit(1)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(pk))
        .expression_attribute_values(":first",string(state_history_key(kind,state_key,first)))
        .expression_attribute_values(":last",string(state_history_key(kind,state_key,seq)))
        .send().await.map_err(|_|unavailable())?;
    page.items().first().map(|row| {
        let (_,version) = text(row,"sk").and_then(|key|key.rsplit_once('#')).ok_or_else(unavailable)?;
        let version = version.parse().map_err(|_|unavailable())?;
        let event = serde_json::from_str(text(row,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())?;
        Ok((version,event))
    }).transpose()
}

pub(super) async fn members_at(app: &App,pk: &str,senders: &BTreeMap<String,u64>) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    if senders.is_empty() || !has_state_history(app,pk).await? { return Ok(result); }
    for (sender,seq) in senders {
        if let Some(event) = state_event_in(app,pk,"m.room.member",sender,0,*seq).await? { result.push(event); }
    }
    Ok(result)
}

pub(super) async fn state_at(app: &App,room: &RoomId,seq: u64) -> Result<Vec<Value>> {
    Ok(versioned_state_at(app,room,seq).await?.into_iter().map(|(_,event)|event).collect())
}

pub(super) async fn versioned_state_at(app: &App,room: &RoomId,seq: u64) -> Result<Vec<(u64,Value)>> {
    let pk = room_partition(room);
    if !has_state_history(app,&pk).await? {
        return Err(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Room predates the historical state index"));
    }
    versioned_state_in(app,room,&pk,0,seq).await
}

async fn state_in(app: &App,room: &RoomId,pk: &str,first: u64,seq: u64) -> Result<Vec<Value>> {
    Ok(versioned_state_in(app,room,pk,first,seq).await?.into_iter().map(|(_,event)|event).collect())
}

async fn versioned_state_in(app: &App,room: &RoomId,pk: &str,first: u64,seq: u64) -> Result<Vec<(u64,Value)>> {
    if first>seq { return Ok(vec![]); }
    let members = membership_rows(app,room).await?;
    let keys = members.iter().map(|row|Ok(("m.room.member",app.user_id(text(row,"sk").ok_or_else(unavailable)?))))
        .chain(["m.room.create","m.room.join_rules","m.room.power_levels","m.room.encryption","m.room.name","m.room.topic","m.room.avatar","m.room.pinned_events","m.room.guest_access","m.room.history_visibility"]
            .into_iter().map(|kind|Ok((kind,String::new())))).collect::<Result<Vec<_>>>()?;
    read_state_keys(app,pk,first,seq,keys).await
}

async fn versioned_membership_in(app: &App,room: &RoomId,pk: &str,first: u64,seq: u64) -> Result<Vec<(u64,Value)>> {
    let keys = membership_rows(app,room).await?.iter()
        .map(|row|Ok(("m.room.member",app.user_id(text(row,"sk").ok_or_else(unavailable)?))))
        .collect::<Result<Vec<_>>>()?;
    read_state_keys(app,pk,first,seq,keys).await
}

async fn read_state_keys(app: &App,pk: &str,first: u64,seq: u64,keys: Vec<(&'static str,String)>) -> Result<Vec<(u64,Value)>> {
    // Preserve output order while bounding per-room concurrent DynamoDB reads.
    let mut requests = Vec::with_capacity(keys.len());
    for (kind,key) in keys {
        requests.push(async move { versioned_state_event(app,pk,kind,&key,first,seq).await });
    }
    let events: Vec<Option<_>> = stream::iter(requests).buffered(4).try_collect().await?;
    Ok(events.into_iter().flatten().collect())
}

pub(super) async fn membership_snapshot(app: &App,room: &str,pk: &str,seq: u64) -> Result<Vec<Value>> {
    if !has_state_history(app,pk).await? {
        return Err(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Room predates the historical state index"));
    }
    let id = RoomId::parse(room).map_err(|_|invalid())?;
    Ok(versioned_membership_in(app,&id,pk,0,seq).await?.into_iter().map(|(_,event)|event).collect())
}

pub(super) async fn state(app: &App, session: &Session, room: &str) -> Result<Vec<Value>> {
    let (partition,_) = authorized_partition(app,session,room).await?;
    let id = RoomId::parse(room).map_err(|_|invalid())?;
    let events = if has_state_history(app,&partition).await? {
        state_in(app,&id,&partition,0,app.head(&partition).await?).await?
    } else {
        current_state(app,&id,read_room(app,&id).await?).await?
    };
    authorized_partition(app,session,room).await?;
    Ok(events)
}

pub(super) async fn legacy_state(app: &App,room: &RoomId) -> Result<Vec<Value>> {
    current_state(app,room,read_room(app,room).await?).await
}

async fn current_state(app: &App,room: &RoomId,state: Room) -> Result<Vec<Value>> {
    let mut events = fixed_state(&app.user_id(&state.creator),state.name.as_deref(),state.topic.as_deref());
    for item in &mut events { decorate_state(room,state.created_at,item); }
    events.retain(|event| !event["type"].as_str().is_some_and(|kind|state.metadata_events.contains_key(kind)));
    events.extend(state.metadata_events.into_values());
    for row in &membership_rows(app,room).await? {
        events.push(member_event(app,room,text(row,"sk").ok_or_else(unavailable)?,state.created_at,row)?);
    }
    Ok(events)
}

pub(super) type Positions = BTreeMap<String,u64>;
pub(super) fn encode(session: &Session, positions: &Positions) -> Result<String> {
    let body = B64.encode(serde_json::to_vec(positions).map_err(|_| unavailable())?);
    Ok(format!("{body}.{}",session.cursor(&format!("rooms:{body}"),0)))
}
pub(super) fn decode(session: &Session, value: Option<&str>) -> Result<Positions> {
    let Some(value) = value else { return Ok(Positions::new()); };
    let (body,tag) = value.split_once('.').filter(|_| value.len() <= 12000).ok_or_else(invalid)?;
    session.parse(&format!("rooms:{body}"),tag)?;
    let positions: Positions = serde_json::from_slice(&B64.decode(body).map_err(|_|invalid())?).map_err(|_|invalid())?;
    Ok(positions)
}

pub(super) fn changed_memberships(invites: &mut serde_json::Map<String,Value>,left: &mut serde_json::Map<String,Value>,prior: &typing::Snapshot,next: &mut typing::Snapshot,full: bool) {
    let mut changed = |room: &str,id: &str| {
        let key = typing::marker(&format!("membership:{room}"));
        let version = typing::marker(id);
        let include = full || prior.get(&key)!=Some(&version);
        next.insert(key,version);
        include
    };
    invites.retain(|room,entry| {
        let id = entry.as_object_mut().and_then(|value|value.remove("invite_id"));
        id.as_ref().and_then(Value::as_str).is_some_and(|id|changed(room,id))
    });
    left.retain(|room,entry|entry["timeline"]["events"][0]["event_id"].as_str().is_some_and(|id|changed(room,id)));
}

pub(super) async fn sliding_membership(app: &App,room: &RoomId,user: &str,status: &str) -> Result<Option<(String,u64,Value)>> {
    // Read only the caller's membership, never target-room history for a nonmember.
    let Some(row) = app.read(&reverse_partition(room),user).await? else { return Ok(None); };
    if text(&row,"membership")!=Some(status) { return Ok(None); }
    let state = read_room(app,room).await?;
    let event = member_event(app,room,user,state.created_at,&row)?;
    let id = event["event_id"].as_str().ok_or_else(unavailable)?.to_owned();
    let ts = event["origin_server_ts"].as_u64().ok_or_else(unavailable)?;
    if status!="invite" { return Ok(Some((id,ts,json!({"membership":status})))); }
    Ok(Some((id,ts,json!({"membership":"invite","invite_state":invite_preview(app,&state,&event)}))))
}

fn invite_preview(app: &App,state: &Room,event: &Value) -> Vec<Value> {
    let creator = app.user_id(&state.creator);
    let mut stripped = fixed_state(&creator,state.name.as_deref(),state.topic.as_deref());
    if let Some(power) = state.metadata_events.get("m.room.power_levels") {
        if let Some(event) = stripped.iter_mut().find(|event|event["type"]=="m.room.power_levels") {
            event["content"] = power["content"].clone();
            event["sender"] = power["sender"].clone();
        }
    }
    stripped.push(json!({"type":"m.room.member","state_key":creator,"sender":creator,"content":{"membership":"join"}}));
    let mut content = event["content"].clone();
    if state.is_direct { content["is_direct"] = json!(true); }
    stripped.push(json!({"type":"m.room.member","state_key":event["state_key"],"sender":event["sender"],"content":content}));
    if let Some(avatar) = state.metadata_events.get("m.room.avatar").filter(|event|event["content"]["url"].is_string()) {
        stripped.push(json!({"type":"m.room.avatar","state_key":"","sender":avatar["sender"],"content":avatar["content"]}));
    }
    stripped
}

pub(super) fn summary(events: &[Value],own_id: &str) -> Value {
    let named = events.iter().any(|event|event["type"]=="m.room.name"
        && event["content"]["name"].as_str().is_some_and(|name|!name.is_empty()));
    let mut joined = 0;
    let mut invited = 0;
    let mut active = Vec::new();
    let mut former = Vec::new();
    for event in events.iter().filter(|event|event["type"]=="m.room.member") {
        let status = event["content"]["membership"].as_str();
        if status==Some("join") { joined += 1; }
        if status==Some("invite") { invited += 1; }
        let Some(id) = event["state_key"].as_str().filter(|id|*id!=own_id) else { continue; };
        let entry = (event["origin_server_ts"].as_u64().unwrap_or(0),id);
        match status {
            Some("join" | "invite") => active.push(entry),
            Some("leave" | "ban") => former.push(entry),
            _ => {},
        }
    }
    let mut result = json!({"m.joined_member_count":joined,"m.invited_member_count":invited});
    if !named {
        let heroes = if active.is_empty() { &mut former } else { &mut active };
        heroes.sort_unstable();
        result["m.heroes"] = json!(heroes.iter().take(5).map(|(_,id)|*id).collect::<Vec<_>>());
    }
    result
}

pub(super) async fn sync_snapshot(app: &App, session: &Session, prior: &Positions, full: bool, timeline_limit: Option<u64>, lazy_members: bool) -> Result<(serde_json::Map<String,Value>, serde_json::Map<String,Value>,serde_json::Map<String,Value>,Positions)> {
    let user = session.user.as_str();
    let mut positions = Positions::new();
    let mut joined = serde_json::Map::new();
    let mut invited = serde_json::Map::new();
    let mut left = serde_json::Map::new();
    for (room,status) in list(app,user).await? {
        let cursor = if status == "join" {
            let partition = room_partition(&room);
            let head = app.head(&partition).await?;
            let since = prior.get(room.as_str()).copied().unwrap_or(0);
            if since > head { return Err(invalid()); }
            positions.insert(room.to_string(),head);
            if !full && prior.contains_key(room.as_str()) && since == head { continue; }
            let after = since.max(head.saturating_sub(timeline_limit.unwrap_or(8).min(8)));
            Some((partition,head,since,after))
        } else { None };
        let state = read_room(app,&room).await?;
        if matches!(status.as_str(),"leave" | "ban") {
            let row = app.read(&user_partition(user),room.as_str()).await?.ok_or_else(unavailable)?;
            let event = member_event(app,&room,user,state.created_at,&row)?;
            if matches!(event["content"]["membership"].as_str(),Some("leave" | "ban")) {
                left.insert(room.to_string(),json!({"state":{"events":[]},"timeline":{"events":[event],"limited":false}}));
            }
            continue;
        }
        let mxid = app.user_id(user);

        if status == "invite" {
            let Some(row) = app.read(&reverse_partition(&room),user).await? else { continue; };
            if text(&row,"membership")!=Some("invite") { continue; }
            let invite = member_event(app,&room,user,state.created_at,&row)?;
            // Keep the persisted invite ID for sync deduplication, not in the stripped state.
            invited.insert(room.to_string(),json!({"invite_state":{"events":invite_preview(app,&state,&invite)},"invite_id":invite["event_id"]}));
        } else if let Some((partition,head,since,after)) = cursor {
            let mut events = current_state(app,&room,state).await?;
            let mut timeline = app.events(&partition,after,head,session).await?;
            if after>since { bundle_page(app,session,&partition,None,head,&mut timeline).await?; }
            let still_joined = app.read(&user_partition(user),room.as_str()).await?
                .is_some_and(|row|text(&row,"membership")==Some("join"));
            if !still_joined { positions.remove(room.as_str()); continue; }
            let prev_batch = session.cursor(&format!("back:{room}"),after);
            let summary = summary(&events,&mxid);
            if has_state_history(app,&partition).await? {
                let initial_state = full || !prior.contains_key(room.as_str());
                events = if initial_state { state_in(app,&room,&partition,0,after).await? }
                    else if after>since { state_in(app,&room,&partition,since+1,after).await? }
                    else { vec![] };
                if lazy_members && !initial_state {
                    let mut needed = std::collections::BTreeSet::new();
                    needed.extend(timeline.iter().filter_map(|event|event["sender"].as_str()));
                    if let Some(heroes) = summary["m.heroes"].as_array() { needed.extend(heroes.iter().filter_map(Value::as_str)); }
                    for existing in events.iter().filter(|event|event["type"]=="m.room.member") {
                        if let Some(id) = existing["state_key"].as_str() { needed.remove(id); }
                    }
                    for id in needed {
                        if let Some(event) = state_event_in(app,&partition,"m.room.member",id,0,after).await? { events.push(event); }
                    }
                }
            }
            joined.insert(room.to_string(),json!({"summary":summary,"state":{"events":events},"timeline":{"events":timeline,"limited":after>since,"prev_batch":prev_batch}}));
        }
    }
    Ok((joined,invited,left,positions))
}
