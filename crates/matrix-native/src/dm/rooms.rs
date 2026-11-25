//! Experimental non-federated rooms. Membership and discovery only.
use super::*;
use aws_sdk_dynamodb::types::ConditionCheck;
use ruma_common::{OwnedRoomId, RoomId, UserId};
use std::collections::BTreeMap;

const ROOM_LIMIT: usize = 24;
const INVITE_LIMIT: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    name: Option<String>,
    topic: Option<String>,
    visibility: Option<String>,
    preset: Option<String>,
    #[serde(default)] invite: Vec<String>,
    #[serde(default)] is_direct: bool,
}

#[derive(Deserialize)]
struct Room {
    creator: String,
    name: Option<String>,
    topic: Option<String>,
    #[serde(default)] is_direct: bool,
    #[serde(default)] created_at: u64,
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

fn reverse_membership(user: &str, room: &RoomId, status: &str) -> Item {
    let mut row = key(&reverse_partition(room),user);
    row.insert("membership".into(),string(status));
    row
}

fn membership(user: &str, room: &RoomId, status: &str) -> Item {
    let mut row = key(&user_partition(user),room.as_str());
    row.insert("membership".into(),string(status));
    row
}

async fn read_room(app: &App, id: &RoomId) -> Result<Room> {
    let row = app.read(&room_partition(id),"state").await?.ok_or_else(not_found)?;
    serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())
}

pub(super) async fn create(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Create>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if body.visibility.as_deref().is_some_and(|v| v != "private") || body.preset.as_deref().is_some_and(|p| p != "private_chat")
        || body.invite.len() > INVITE_LIMIT || body.name.as_ref().is_some_and(|s|s.len()>255) || body.topic.as_ref().is_some_and(|s|s.len()>1024) { return Err(invalid()); }
    let room = RoomId::parse(format!("!{}:{}",random()?,app.server)).map_err(|_| unavailable())?;
    let mut actions = vec![roster_check(&app,&session.user).await?, reserve_slot(&app,&user_partition(&session.user),ROOM_LIMIT)?, insert(&app,membership(&session.user,&room,"join"))?,
        insert(&app,reverse_membership(&session.user,&room,"join"))?];
    let mut invitees = std::collections::BTreeSet::new();
    for id in &body.invite {
        let id = UserId::parse(id.as_str()).map_err(|_|invalid())?;
        let user = local_user(&app,&id)?.to_owned();
        if user == session.user || !invitees.insert(user.clone()) { continue; }
        actions.push(roster_check(&app,&user).await?);
        actions.push(reserve_slot(&app,&user_partition(&user),ROOM_LIMIT)?);
        actions.push(insert(&app,membership(&user,&room,"invite"))?);
        actions.push(insert(&app,reverse_membership(&user,&room,"invite"))?);
    }
    let mut count = key(&reverse_partition(&room),"#count");
    count.insert("room_count".into(),number((1+invitees.len()) as u64));
    actions.push(insert(&app,count)?);
    let mut state = key(&room_partition(&room),"state");
    let data = json!({"creator":session.user,"name":body.name,"topic":body.topic,"is_direct":body.is_direct,"created_at":now_ms()});
    state.insert("json".into(),string(data.to_string()));
    actions.push(insert(&app,state)?);
    app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.map_err(|_|unavailable())?;
    Ok(Json(json!({"room_id":room})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Invite { user_id: String }

pub(super) async fn invite(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, Json(body): Json<Invite>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_| invalid())?;
    if !app.read(&user_partition(&session.user),room.as_str()).await?.is_some_and(|row| text(&row,"membership") == Some("join")) { return Err(forbidden()); }
    let state = read_room(&app,&room).await?;
    if state.creator != session.user { return Err(forbidden()); }
    let id = UserId::parse(body.user_id).map_err(|_| invalid())?;
    let user = local_user(&app,&id)?;
    let check = roster_check(&app,user).await?;
    if app.read(&user_partition(user),room.as_str()).await?.is_some() { return Ok(Json(json!({}))); }
    let result = app.db().await.transact_write_items().transact_items(check)
        .transact_items(roster_check(&app,&session.user).await?)
        .transact_items(reserve_slot(&app,&user_partition(user),ROOM_LIMIT)?)
        .transact_items(reserve_slot(&app,&reverse_partition(&room),1+INVITE_LIMIT)?)
        .transact_items(insert(&app,reverse_membership(user,&room,"invite"))?)
        .transact_items(insert(&app,membership(user,&room,"invite"))?).send().await;
    if result.is_err() && app.read(&user_partition(user),room.as_str()).await?.is_none() { return Err(unavailable()); }
    Ok(Json(json!({})))
}

pub(super) async fn join(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let room = RoomId::parse(id).map_err(|_| invalid())?;
    let pk = user_partition(&session.user);
    let row = app.read(&pk,room.as_str()).await?.ok_or_else(forbidden)?;
    if text(&row,"membership") == Some("join") { return Ok(Json(json!({"room_id":room}))); }
    let update = |pk: &str, sk: &str| Update::builder().table_name(&app.table).set_key(Some(key(pk,sk)))
        .condition_expression("membership = :invite").update_expression("SET membership = :join")
        .expression_attribute_values(":invite",string("invite")).expression_attribute_values(":join",string("join"))
        .build().map_err(|_| unavailable());
    let directory = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
        .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
    let result = app.db().await.transact_write_items().transact_items(roster_check(&app,&session.user).await?)
        .transact_items(TransactWriteItem::builder().update(directory).build())
        .transact_items(TransactWriteItem::builder().update(update(&pk,room.as_str())?).build())
        .transact_items(TransactWriteItem::builder().update(update(&reverse_partition(&room),&session.user)?).build()).send().await;
    if result.is_err() && !app.read(&pk,room.as_str()).await?.is_some_and(|row| text(&row,"membership") == Some("join")) { return Err(unavailable()); }
    Ok(Json(json!({"room_id":room})))
}

pub(super) async fn list(app: &App, user: &str) -> Result<Vec<(OwnedRoomId,String)>> {
    if !app.experimental_rooms { return Ok(vec![]); }
    let mut rooms = Vec::new();
    {
        let page = app.db().await.query().table_name(&app.table).consistent_read(true).limit((ROOM_LIMIT+1) as i32)
            .key_condition_expression("pk = :pk AND begins_with(sk,:room)").expression_attribute_values(":pk",string(user_partition(user)))
            .expression_attribute_values(":room",string("!")).send().await.map_err(|_| unavailable())?;
        for row in page.items() {
            rooms.push((RoomId::parse(text(row,"sk").ok_or_else(unavailable)?).map_err(|_|unavailable())?,
                text(row,"membership").ok_or_else(unavailable)?.to_owned()));
        }
        if page.last_evaluated_key.is_some_and(|key| !key.is_empty()) || rooms.len()>ROOM_LIMIT { return Err(unavailable()); }
    }
    Ok(rooms)
}

pub(super) async fn authorized_partition(app: &App, session: &Session, room: &str) -> Result<(String,bool)> {
    if room == app.room_id() {
        return if member(&session.user) { Ok((app.room_partition().into(),false)) } else { Err(forbidden()) };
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
    let mut users = std::collections::BTreeSet::from([user.to_owned()]);
    if member(user) { users.extend(["alice".into(),"bob".into()]); }
    for (room,status) in list(app,user).await? {
        if status == "join" { users.extend(joined_users(app,&room).await?); }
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
    if member(user) || app.experimental_rooms { Ok(()) } else { Err(forbidden()) }
}

async fn joined_users(app: &App, room: &RoomId) -> Result<Vec<String>> {
    let page = app.db().await.query().table_name(&app.table).consistent_read(true).limit((INVITE_LIMIT+3) as i32)
        .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(reverse_partition(room)))
        .send().await.map_err(|_|unavailable())?;
    if page.last_evaluated_key().is_some() { return Err(unavailable()); }
    page.items().iter().filter(|row| text(row,"membership") == Some("join"))
        .map(|row| text(row,"sk").map(str::to_owned).ok_or_else(unavailable)).collect()
}

fn member_event(app: &App, room: &RoomId, user: &str, origin: u64) -> Value {
    let sender = app.user_id(user);
    json!({"type":"m.room.member","state_key":sender,"sender":sender,"content":{"membership":"join"},
        "event_id":format!("${}",digest(&format!("{room}:m.room.member:{sender}"))),"origin_server_ts":origin})
}

pub(super) async fn members(app: &App, session: &Session, room: &str) -> Result<Vec<Value>> {
    authorized_partition(app,session,room).await?;
    let id = RoomId::parse(room).map_err(|_|invalid())?;
    let origin = read_room(app,&id).await?.created_at;
    Ok(joined_users(app,&id).await?.iter().map(|user| member_event(app,&id,user,origin)).collect())
}

pub(super) async fn state(app: &App, session: &Session, room: &str) -> Result<Vec<Value>> {
    authorized_partition(app,session,room).await?;
    let (joined,_,_) = sync_snapshot(app,session,&Positions::new(),true).await?;
    joined.get(room).and_then(|entry| entry["state"]["events"].as_array()).cloned().ok_or_else(not_found)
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
    if positions.len() > ROOM_LIMIT { return Err(invalid()); }
    Ok(positions)
}

pub(super) async fn sync_snapshot(app: &App, session: &Session, prior: &Positions, full: bool) -> Result<(serde_json::Map<String,Value>, serde_json::Map<String,Value>,Positions)> {
    let user = session.user.as_str();
    let mut positions = Positions::new();
    let mut joined = serde_json::Map::new();
    let mut invited = serde_json::Map::new();
    for (room,status) in list(app,user).await? {
        let cursor = if status == "join" {
            let partition = room_partition(&room);
            let head = app.head(&partition).await?;
            let since = prior.get(room.as_str()).copied().unwrap_or(0);
            if since > head { return Err(invalid()); }
            positions.insert(room.to_string(),head);
            if !full && prior.contains_key(room.as_str()) && since == head { continue; }
            let after = since.max(head.saturating_sub(8));
            Some((partition,head,since,after))
        } else { None };
        let state = read_room(app,&room).await?;
        let creator = app.user_id(&state.creator);
        let mxid = app.user_id(user);
        let event = |kind: &str, state_key: &str, content: Value| json!({"type":kind,"state_key":state_key,"sender":creator,"content":content});
        let mut events = vec![
            event("m.room.create","",json!({"creator":creator,"room_version":"6","m.federate":false})),
            event("m.room.join_rules","",json!({"join_rule":"invite"})),
            event("m.room.encryption","",json!({"algorithm":"m.megolm.v1.aes-sha2"})),
            event("m.room.member",&creator,json!({"membership":"join"})),
        ];
        if let Some(name) = state.name { events.push(event("m.room.name","",json!({"name":name}))); }
        if let Some(topic) = state.topic { events.push(event("m.room.topic","",json!({"topic":topic}))); }
        if status == "invite" {
            events.push(event("m.room.member",&mxid,json!({"membership":"invite","is_direct":state.is_direct})));
            invited.insert(room.to_string(),json!({"invite_state":{"events":events}}));
        } else if let Some((partition,head,since,after)) = cursor {
            events.retain(|event| event["type"] != "m.room.member");
            for item in &mut events {
                let signature = format!("{}:{}:{}",room,item["type"],item["state_key"]);
                item["event_id"] = json!(format!("${}",digest(&signature)));
                item["origin_server_ts"] = json!(state.created_at);
            }
            events.extend(joined_users(app,&room).await?.iter().map(|user| member_event(app,&room,user,state.created_at)));
            let timeline = app.events(&partition,after,head,session).await?;
            let prev_batch = session.cursor(&format!("back:{room}"),after);
            joined.insert(room.to_string(),json!({"state":{"events":events},"timeline":{"events":timeline,"limited":after>since,"prev_batch":prev_batch}}));
        }
    }
    Ok((joined,invited,positions))
}
