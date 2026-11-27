//! Directional timestamp lookup over a room's local timeline.
use super::*;

pub(super) const INDEX_VERSION: &str = "timestamp_indexed";

fn sort_key(ts: u64, seq: u64) -> String { format!("time#{ts:020}#{seq:020}") }

pub(super) fn index(app: &App,partition: &str,seq: u64,event: &Value) -> Result<TransactWriteItem> {
    let id = event["event_id"].as_str().ok_or_else(unavailable)?;
    let timestamp = event["origin_server_ts"].as_u64().ok_or_else(unavailable)?;
    let mut item = key(partition,&sort_key(timestamp,seq));
    item.insert("event_id".into(),string(id));
    item.insert("origin_server_ts".into(),number(timestamp));
    let put = Put::builder().table_name(&app.table).set_item(Some(item))
        .condition_expression("attribute_not_exists(pk)").build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

#[derive(Deserialize)]
pub(super) struct TimestampQuery { ts: u64, dir: String }

pub(super) async fn lookup(State(app): State<Arc<App>>,headers: HeaderMap,Path(room): Path<String>,Query(query): Query<TimestampQuery>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let forward = match query.dir.as_str() { "f"=>true, "b"=>false, _=>return Err(invalid()) };
    let covered = experimental && app.read(&partition,"state").await?.as_ref()
        .and_then(|row|row.get(INDEX_VERSION)).and_then(|value|value.as_bool().ok()).copied().unwrap_or(false);
    if !covered {
        return Err(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Room has no complete timestamp index"));
    }
    // Resolve equal timestamps by local timeline position in the requested direction.
    let (first,last) = if forward { (sort_key(query.ts,0),sort_key(u64::MAX,u64::MAX)) }
        else { (sort_key(0,0),sort_key(query.ts,u64::MAX)) };
    let page = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(forward).limit(1)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(&partition)).expression_attribute_values(":first",string(first))
        .expression_attribute_values(":last",string(last)).send().await.map_err(|_|unavailable())?;
    app.auth(&headers).await?;
    rooms::authorized_partition(&app,&session,&room).await?;
    let row = page.items().first().ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","No local event in that direction"))?;
    Ok(Json(json!({"event_id":text(row,"event_id").ok_or_else(unavailable)?,"origin_server_ts":integer(row,"origin_server_ts").ok_or_else(unavailable)?})))
}
