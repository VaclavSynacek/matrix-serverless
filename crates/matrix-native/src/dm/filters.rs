//! Bounded sync filter storage; only timeline limits are supported for now.
use super::*;
use ruma_common::UserId;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter { room: Option<RoomFilter> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomFilter { timeline: Option<Timeline> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline { limit: Option<u64> }

fn limit(value: &Value) -> Result<Option<u64>> {
    let filter: Filter = serde_json::from_value(value.clone()).map_err(|_|invalid())?;
    Ok(filter.room.and_then(|room|room.timeline).and_then(|timeline|timeline.limit))
}
fn partition(user: &str) -> String { format!("filters#{user}") }
fn missing() -> Error { Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Filter not found") }
fn authorize(app: &App,session: &Session,user: &str) -> Result<()> {
    let id = UserId::parse(user).map_err(|_|invalid())?;
    if id.as_str()!=app.user_id(&session.user) { return Err(forbidden()); }
    Ok(())
}
async fn load(app: &App,user: &str) -> Result<(Option<String>,BTreeMap<String,Value>)> {
    match app.read(&partition(user),"data").await? {
        None => Ok((None,BTreeMap::new())),
        Some(row) => {
            let raw = text(&row,"json").ok_or_else(unavailable)?;
            let values = serde_json::from_str(raw).map_err(|_|unavailable())?;
            Ok((Some(raw.to_owned()),values))
        }
    }
}

pub(super) async fn sync_limit(app: &App,session: &Session,raw: Option<&str>) -> Result<Option<u64>> {
    let Some(raw) = raw else { return Ok(None); };
    if raw.starts_with('{') {
        return limit(&serde_json::from_str(raw).map_err(|_|invalid())?);
    }
    let (_,entries) = load(app,&session.user).await?;
    limit(entries.get(raw).ok_or_else(missing)?)
}

pub(super) async fn create(State(app): State<Arc<App>>,headers: HeaderMap,Path(user): Path<String>,Json(body): Json<Value>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    authorize(&app,&session,&user)?;
    limit(&body)?;
    let id = digest(&body.to_string());
    for attempt in 0..6 {
        let (old,mut entries) = load(&app,&session.user).await?;
        if entries.contains_key(&id) { return Ok(Json(json!({"filter_id":id}))); }
        if entries.len()>=32 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many saved filters")); }
        entries.insert(id.clone(),body.clone());
        let mut row = key(&partition(&session.user),"data");
        row.insert("json".into(),string(serde_json::to_string(&entries).map_err(|_|unavailable())?));
        let put = app.db().await.put_item().table_name(&app.table).set_item(Some(row));
        let put = if let Some(old) = old {
            put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old))
        } else { put.condition_expression("attribute_not_exists(pk)") };
        match put.send().await {
            Ok(_) => return Ok(Json(json!({"filter_id":id}))),
            Err(e) if e.as_service_error().is_some_and(|e|e.is_conditional_check_failed_exception()) => {
                tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
            },
            Err(_) => return Err(unavailable()),
        }
    }
    Err(unavailable())
}
pub(super) async fn get_filter(State(app): State<Arc<App>>,headers: HeaderMap,Path((user,id)): Path<(String,String)>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    authorize(&app,&session,&user)?;
    let (_,mut entries) = load(&app,&session.user).await?;
    Ok(Json(entries.remove(&id).ok_or_else(missing)?))
}