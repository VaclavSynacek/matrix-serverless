//! Local Matrix read receipts, separated by thread and private where requested.
use super::*;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub(super) struct Input { thread_id: Option<String> }

#[derive(Debug,Clone,Deserialize,Serialize)]
struct Receipt {
    event_id: String, seq: u64, ts: u64,
    #[serde(default,skip_serializing_if="Option::is_none")]
    thread_id: Option<String>,
}

type Receipts = BTreeMap<String,BTreeMap<String,Receipt>>;

fn partition(room: &str) -> String { format!("receipts#{room}") }

pub(super) fn index_action(app: &App, room_partition: &str, event: &str, seq: u64) -> Result<TransactWriteItem> {
    index_action_with_thread(app,room_partition,event,seq,None)
}

pub(super) fn index_action_with_thread(app: &App,room_partition: &str,event: &str,seq: u64,thread: Option<&str>) -> Result<TransactWriteItem> {
    let mut row = key(room_partition,&format!("id#{event}"));
    row.insert("seq".into(),number(seq));
    if let Some(root) = thread { row.insert("thread_root".into(),string(root)); }
    let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

async fn read(app: &App,room: &str) -> Result<(Option<String>,Receipts)> {
    match app.read(&partition(room),"data").await? {
        Some(row) => {
            let raw = text(&row,"json").ok_or_else(unavailable)?;
            Ok((Some(raw.into()),serde_json::from_str(raw).map_err(|_|unavailable())?))
        },
        None => Ok((None,Receipts::new())),
    }
}

pub(super) async fn set(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,kind,event)): Path<(String,String,String)>,Json(body): Json<Input>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if !matches!(kind.as_str(),"m.read" | "m.read.private" | "m.fully_read")
        || kind=="m.fully_read" && body.thread_id.is_some() { return Err(invalid()); }
    apply(&app,&session,&room,[(kind,event,body.thread_id)]).await
}

#[derive(Deserialize)]
pub(super) struct Markers {
    #[serde(rename="m.fully_read")] fully_read: Option<String>,
    #[serde(rename="m.read")] read: Option<String>,
    #[serde(rename="m.read.private")] private: Option<String>,
}

pub(super) async fn set_markers(State(app): State<Arc<App>>,headers: HeaderMap,Path(room): Path<String>,Json(body): Json<Markers>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let entries = [("m.fully_read",body.fully_read),("m.read",body.read),("m.read.private",body.private)]
        .into_iter().filter_map(|(kind,event)|event.map(|event|(kind.to_owned(),event,None))).collect::<Vec<_>>();
    apply(&app,&session,&room,entries).await
}

async fn apply(app: &App,session: &Session,room: &str,entries: impl IntoIterator<Item=(String,String,Option<String>)>) -> Result<Json<Value>> {
    let (timeline,experimental) = rooms::authorized_partition(app,session,room).await?;
    let mut updates = Vec::new();
    for (kind,event,thread_id) in entries {
        ruma_common::EventId::parse(event.as_str()).map_err(|_|invalid())?;
        let index = app.read(&timeline,&format!("id#{event}")).await?
            .ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Unknown room event"))?;
        let seq = integer(&index,"seq").ok_or_else(unavailable)?;
        if let Some(thread) = thread_id.as_deref() {
            if thread.len()>255 { return Err(invalid()); }
            if thread!="main" { ruma_common::EventId::parse(thread).map_err(|_|invalid())?; }
            let row = app.read(&timeline,&event_key(seq)).await?.ok_or_else(unavailable)?;
            let target = event_response(&row,session)?;
            let relation = &target["content"]["m.relates_to"];
            let root = text(&index,"thread_root").or_else(||(reactions::relation_type(&target["content"])==Some("m.thread")).then(||relation["event_id"].as_str()).flatten());
            let valid = if thread=="main" {root.is_none()}
                else {root==Some(thread) || (thread==event && target["type"]=="m.room.encrypted" && root.is_none())};
            if !valid { return Err(invalid()); }
        }
        let slot = thread_id.as_ref().map_or(kind.clone(),|thread|format!("{kind}#{thread}"));
        updates.push((slot,Receipt {event_id:event,seq,ts:now_ms(),thread_id}));
    }
    for attempt in 0..6 {
        let (old,mut receipts) = read(app,room).await?;
        let by_user = receipts.entry(session.user.clone()).or_default();
        let mut changed = false;
        for (kind,receipt) in &updates {
            if by_user.get(kind).is_some_and(|previous|previous.seq>=receipt.seq) { continue; }
            by_user.insert(kind.clone(),receipt.clone());
            changed = true;
        }
        if !changed { return Ok(Json(json!({}))); }
        let encoded = serde_json::to_string(&receipts).map_err(|_|unavailable())?;
        if encoded.len()>20_000 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Room receipt storage limit reached")); }
        let mut item = key(&partition(room),"data");
        item.insert("json".into(),string(encoded));
        let put = Put::builder().table_name(&app.table).set_item(Some(item));
        let put = match old {
            Some(old) => put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old)),
            None => put.condition_expression("attribute_not_exists(pk)"),
        }.build().map_err(|_|unavailable())?;
        let mut request = app.db().await.transact_write_items().transact_items(TransactWriteItem::builder().put(put).build());
        if experimental {
            let id = ruma_common::RoomId::parse(room).map_err(|_|invalid())?;
            request = request.transact_items(rooms::membership_check(app,&id,&session.user)?);
        }
        if request.send().await.is_ok() { return Ok(Json(json!({}))); }
        rooms::authorized_partition(app,session,room).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

fn marker(receipts: &Receipts,user: &str) -> Option<Value> {
    receipts.get(user).and_then(|kinds|kinds.get("m.fully_read")).map(|receipt|json!({"event_id":receipt.event_id}))
}

pub(super) async fn fully_read(app: &App,session: &Session,room: &str) -> Result<Json<Value>> {
    let (_,receipts) = read(app,room).await?;
    marker(&receipts,&session.user).map(Json).ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Read marker not set"))
}

pub(super) async fn sync(app: &App,session: &Session,room: &str,prior: &typing::Snapshot,next: &mut typing::Snapshot,joined: &mut serde_json::Map<String,Value>) -> Result<()> {
    let (receipts,marker) = room_events(app,session,room,prior,next,true,true,true).await?;
    if let Some(marker) = marker {
        let entry = joined.entry(room.to_owned()).or_insert_with(||json!({}));
        entry["account_data"] = json!({"events":[marker]});
    }
    if !receipts.is_empty() {
        let entry = joined.entry(room.to_owned()).or_insert_with(||json!({}));
        let events = &mut entry["ephemeral"]["events"];
        if events.is_null() { *events = json!([]); }
        events.as_array_mut().ok_or_else(unavailable)?.extend(receipts);
    }
    Ok(())
}

pub(super) async fn room_events(app: &App,session: &Session,room: &str,prior: &typing::Snapshot,next: &mut typing::Snapshot,include_receipts: bool,include_marker: bool,all_frames: bool) -> Result<(Vec<Value>,Option<Value>)> {
    let (_,receipts) = read(app,room).await?;
    let mut fully_read = None;
    if let Some(content) = marker(&receipts,&session.user).filter(|_|include_marker) {
        let id = typing::marker(&format!("fully-read:{room}"));
        let state = typing::marker(&content.to_string());
        next.insert(id.clone(),state.clone());
        if prior.get(&id)!=Some(&state) {
            fully_read = Some(json!({"type":"m.fully_read","content":content}));
        }
    }
    if !include_receipts { return Ok((vec![],fully_read)); }
    let mut frames: Vec<Value> = Vec::new();
    for (user,kinds) in receipts {
        let mxid = app.user_id(&user);
        for (slot,receipt) in kinds {
            let kind = slot.split_once('#').map_or(slot.as_str(),|(kind,_)|kind);
            if kind=="m.fully_read" || (kind=="m.read.private" && user!=session.user) { continue; }
            let mut value = json!({"ts":receipt.ts});
            if let Some(thread) = receipt.thread_id { value["thread_id"] = json!(thread); }
            // Each Matrix receipt map has one cell per event, kind and user.
            // Pack non-colliding scopes together into as few events as possible.
            let index = frames.iter().position(|frame|frame[&receipt.event_id][kind][&mxid].is_null())
                .unwrap_or(frames.len());
            if index==frames.len() { frames.push(json!({})); }
            frames[index][&receipt.event_id][kind][&mxid] = value;
        }
    }
    if frames.is_empty() { return Ok((vec![],fully_read)); }
    let mut events = frames.into_iter().map(|content|json!({"type":"m.receipt","content":content})).collect::<Vec<_>>();
    let id = typing::marker(&format!("receipts:{room}"));
    let state = typing::marker(&serde_json::to_string(&events).map_err(|_|unavailable())?);
    if all_frames || events.len()==1 {
        next.insert(id.clone(),state.clone());
        if prior.get(&id)==Some(&state) { events.clear(); }
        return Ok((events,fully_read));
    }
    // Sliding Sync can carry only one receipt event per room per response.
    // Keep the acknowledged frame count in the signed cursor so retries are
    // deterministic and the next poll drains any remaining collision frames.
    let sent = prior.get(&id).and_then(|cursor|cursor.split_once(':'))
        .filter(|(snapshot,_)|*snapshot==state).and_then(|(_,count)|count.parse::<usize>().ok()).unwrap_or(0).min(events.len());
    let next_frame = events.into_iter().nth(sent).into_iter().collect::<Vec<_>>();
    let count = sent+next_frame.len();
    next.insert(id,format!("{state}:{count}"));
    Ok((next_frame,fully_read))
}
