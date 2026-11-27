//! Local unthreaded Matrix read receipts, private to the account where requested.
use super::*;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub(super) struct Input { thread_id: Option<String> }

#[derive(Debug,Clone,Deserialize,Serialize)]
struct Receipt { event_id: String, seq: u64, ts: u64 }

type Receipts = BTreeMap<String,BTreeMap<String,Receipt>>;

fn partition(room: &str) -> String { format!("receipts#{room}") }

pub(super) fn index_action(app: &App, room_partition: &str, event: &str, seq: u64) -> Result<TransactWriteItem> {
    let mut row = key(room_partition,&format!("id#{event}"));
    row.insert("seq".into(),number(seq));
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
    if !matches!(kind.as_str(),"m.read" | "m.read.private") || body.thread_id.is_some() { return Err(invalid()); }
    ruma_common::EventId::parse(event.as_str()).map_err(|_|invalid())?;
    let (timeline,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let index = app.read(&timeline,&format!("id#{event}")).await?
        .ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Unknown room event"))?;
    let seq = integer(&index,"seq").ok_or_else(unavailable)?;
    let receipt = Receipt {event_id:event,seq,ts:now_ms()};
    for attempt in 0..6 {
        let (old,mut receipts) = read(&app,&room).await?;
        let by_user = receipts.entry(session.user.clone()).or_default();
        if by_user.get(&kind).is_some_and(|previous|previous.seq>=seq) { return Ok(Json(json!({}))); }
        by_user.insert(kind.clone(),receipt.clone());
        let encoded = serde_json::to_string(&receipts).map_err(|_|unavailable())?;
        if encoded.len()>20_000 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Room receipt storage limit reached")); }
        let mut item = key(&partition(&room),"data");
        item.insert("json".into(),string(encoded));
        let put = Put::builder().table_name(&app.table).set_item(Some(item));
        let put = match old {
            Some(old) => put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old)),
            None => put.condition_expression("attribute_not_exists(pk)"),
        }.build().map_err(|_|unavailable())?;
        let mut request = app.db().await.transact_write_items().transact_items(TransactWriteItem::builder().put(put).build());
        if experimental {
            let id = ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?;
            request = request.transact_items(rooms::membership_check(&app,&id,&session.user)?);
        }
        if request.send().await.is_ok() { return Ok(Json(json!({}))); }
        rooms::authorized_partition(&app,&session,&room).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

pub(super) async fn sync(app: &App,session: &Session,room: &str,prior: &typing::Snapshot,next: &mut typing::Snapshot,joined: &mut serde_json::Map<String,Value>) -> Result<()> {
    let (_,receipts) = read(app,room).await?;
    let mut visible = json!({});
    for (user,kinds) in receipts {
        let mxid = app.user_id(&user);
        for (kind,receipt) in kinds {
            if kind=="m.read.private" && user!=session.user { continue; }
            visible[&receipt.event_id][&kind][&mxid] = json!({"ts":receipt.ts});
        }
    }
    if visible.as_object().is_none_or(|value|value.is_empty()) { return Ok(()); }
    let id = typing::marker(&format!("receipts:{room}"));
    let state = typing::marker(&visible.to_string());
    next.insert(id.clone(),state.clone());
    if prior.get(&id)==Some(&state) { return Ok(()); }
    let entry = joined.entry(room.to_owned()).or_insert_with(||json!({}));
    let events = &mut entry["ephemeral"]["events"];
    if events.is_null() { *events = json!([]); }
    events.as_array_mut().ok_or_else(unavailable)?.push(json!({"type":"m.receipt","content":visible}));
    Ok(())
}
