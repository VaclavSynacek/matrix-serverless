//! Bounded room typing state. Expiration is enforced by readers, not DynamoDB TTL timing.
use super::*;
use axum::extract::Path;
use ruma_common::RoomId;

const MAX_TIMEOUT: u64 = 60_000;

#[derive(Deserialize)]
pub(super) struct Typing { typing: bool, timeout: Option<u64> }

fn partition(room: &str) -> String { format!("typing#{room}") }

pub(super) async fn set(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,user)): Path<(String,String)>,Json(body): Json<Typing>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if app.user_id(&session.user)!=user { return Err(forbidden()); }
    let (_,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let now = now_ms();
    let deadline = if body.typing {now+body.timeout.unwrap_or(30_000).min(MAX_TIMEOUT)} else {now};
    let mut row = key(&partition(&room),&session.user);
    row.insert("deadline".into(),number(deadline));
    // Cleanup is independent of correctness, and may be arbitrarily delayed.
    row.insert("expires".into(),number(deadline.div_ceil(1000)));
    if experimental {
        let id = RoomId::parse(room).map_err(|_|invalid())?;
        let put = Put::builder().table_name(&app.table).set_item(Some(row)).build().map_err(|_|unavailable())?;
        app.db().await.transact_write_items().transact_items(rooms::membership_check(&app,&id,&session.user)?)
            .transact_items(TransactWriteItem::builder().put(put).build()).send().await.map_err(|_|unavailable())?;
    } else {
        app.db().await.put_item().table_name(&app.table).set_item(Some(row)).send().await.map_err(|_|unavailable())?;
    }
    Ok(Json(json!({})))
}

async fn active(app: &App,room: &str) -> Result<Vec<String>> {
    let page = app.db().await.query().table_name(&app.table).consistent_read(true)
        .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(partition(room)))
        .limit(16).send().await.map_err(|_|unavailable())?;
    if page.last_evaluated_key().is_some_and(|key|!key.is_empty()) { return Err(unavailable()); }
    let now = now_ms();
    let mut members = None;
    let mut active = Vec::new();
    for row in page.items() {
        if integer(row,"deadline").unwrap_or(0)<=now { continue; }
        let user = text(row,"sk").ok_or_else(unavailable)?;
        if room==app.room_id() {
            if !app.fixture_member(user) { continue; }
        } else {
            if members.is_none() {
                let id = RoomId::parse(room).map_err(|_|unavailable())?;
                members=Some(rooms::joined_users(app,&id).await?);
            }
            if !members.as_ref().is_some_and(|members|members.iter().any(|member|member==user)) { continue; }
        }
        if app.managed_users && app.read("roster",user).await?.is_none() { continue; }
        active.push(app.user_id(user));
    }
    Ok(active)
}

pub(super) fn marker(input: &str) -> String { digest(input)[..22].to_owned() }

pub(super) type Snapshot = std::collections::BTreeMap<String,String>;

pub(super) fn encode(session: &Session, snapshot: &Snapshot) -> Result<String> {
    let body = B64.encode(serde_json::to_vec(snapshot).map_err(|_|unavailable())?);
    Ok(format!("{body}.{}",session.cursor(&format!("typing:{body}"),0)))
}

pub(super) fn decode(session: &Session, value: Option<&str>) -> Result<Snapshot> {
    let Some(value) = value else { return Ok(Snapshot::new()); };
    let (body,tag) = value.split_once('.').filter(|_|value.len()<=6000).ok_or_else(invalid)?;
    session.parse(&format!("typing:{body}"),tag)?;
    let snapshot: Snapshot = serde_json::from_slice(&B64.decode(body).map_err(|_|invalid())?).map_err(|_|invalid())?;
    if snapshot.len()>75 { return Err(invalid()); }
    Ok(snapshot)
}

pub(super) async fn sync(app: &App,session: &Session,prior: &Snapshot,positions: &rooms::Positions,fixture_member: bool,joined: &mut serde_json::Map<String,Value>) -> Result<Snapshot> {
    let fixture_room = app.room_id();
    let mut next = Snapshot::new();
    for room in positions.keys().map(String::as_str).chain(fixture_member.then_some(fixture_room.as_str())) {
        if let Some(event) = room_event(app,room,prior,&mut next).await? {
            let value = joined.entry(room.to_owned()).or_insert_with(||json!({}));
            value["ephemeral"] = json!({"events":[event]});
        }
        receipts::sync(app,session,room,prior,&mut next,joined).await?;
    }
    Ok(next)
}

pub(super) async fn room_event(app: &App,room: &str,prior: &Snapshot,next: &mut Snapshot) -> Result<Option<Value>> {
    let roster = active(app,room).await?;
    let room_digest = marker(room);
    let current = if roster.is_empty() { None } else {
        let encoded = serde_json::to_string(&roster).map_err(|_|unavailable())?;
        let state = marker(&encoded);
        next.insert(room_digest.clone(),state.clone());
        Some(state)
    };
    Ok((prior.get(&room_digest)!=current.as_ref()).then(||json!({"type":"m.typing","content":{"user_ids":roster}})))
}
