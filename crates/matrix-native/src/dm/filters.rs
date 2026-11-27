//! Bounded sync filter storage for timeline limits and lazy member state.
use super::*;
use ruma_common::UserId;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter { room: Option<RoomFilter> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomFilter { timeline: Option<Timeline>, state: Option<StateFilter> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFilter {
    #[serde(default)] lazy_load_members: bool,
    #[serde(default,rename="include_redundant_members")] _include_redundant_members: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline { limit: Option<u64> }

#[derive(Default)]
pub(super) struct Options { pub timeline_limit: Option<u64>, pub lazy_members: bool }

fn parse(value: &Value) -> Result<Options> {
    let filter: Filter = serde_json::from_value(value.clone()).map_err(|_|invalid())?;
    let Some(room) = filter.room else { return Ok(Options::default()); };
    Ok(Options {
        timeline_limit:room.timeline.and_then(|timeline|timeline.limit),
        lazy_members:room.state.is_some_and(|state|state.lazy_load_members),
    })
}

impl Options {
    pub fn filter_members(&self, joined: &mut serde_json::Map<String,Value>, user: &str, prior: &rooms::Positions, full: bool) {
        if !self.lazy_members { return; }
        for (id,room) in joined.iter_mut() {
            // A limited incremental timeline must not lose membership changes in its gap.
            if !full && prior.contains_key(id) && room["timeline"]["limited"]==true { continue; }
            let mut visible = std::collections::HashSet::from([user.to_owned()]);
            if let Some(heroes) = room["summary"]["m.heroes"].as_array() {
                visible.extend(heroes.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            if let Some(events) = room["timeline"]["events"].as_array() {
                for event in events {
                    if let Some(sender) = event["sender"].as_str() { visible.insert(sender.into()); }
                    if event["type"]=="m.room.member" {
                        if let Some(target) = event["state_key"].as_str() { visible.insert(target.into()); }
                    }
                }
            }
            if let Some(state) = room["state"]["events"].as_array_mut() {
                state.retain(|event|event["type"]!="m.room.member" || event["state_key"].as_str().is_some_and(|id|visible.contains(id)));
            }
        }
    }
}
#[derive(Default,Deserialize)]
#[serde(default)]
pub(super) struct RoomEventFilter {
    types: Option<Vec<String>>,
    not_types: Vec<String>,
    senders: Option<Vec<String>>,
    not_senders: Vec<String>,
    contains_url: Option<bool>,
    pub lazy_load_members: bool,
    limit: Option<u64>,
    rooms: Option<Vec<String>>,
    not_rooms: Vec<String>,
}

// Matrix event-type filters use '*' as a wildcard, not a regular expression.
fn matches_type(mut value: &str,pattern: &str) -> bool {
    let Some((first,rest)) = pattern.split_once('*') else { return value==pattern; };
    let Some(remainder) = value.strip_prefix(first) else { return false; };
    let (middle,last) = rest.rsplit_once('*').unwrap_or(("",rest));
    let Some(remainder) = remainder.strip_suffix(last) else { return false; };
    value = remainder;
    for part in middle.split('*') {
        let Some(index) = value.find(part) else { return false; };
        value = &value[index+part.len()..];
    }
    true
}

impl RoomEventFilter {
    pub fn parse(raw: Option<&str>) -> Result<Self> {
        match raw {
            Some(raw) if raw.len()<=8192 => serde_json::from_str(raw).map_err(|_|invalid()),
            Some(_) => Err(invalid()),
            None => Ok(Self::default()),
        }
    }

    pub fn limit(&self,requested: Option<u64>) -> u64 { requested.or(self.limit).unwrap_or(10).min(50) }

    pub fn matches(&self,event: &Value,room: &str) -> bool {
        let kind = event["type"].as_str().unwrap_or_default();
        let sender = event["sender"].as_str().unwrap_or_default();
        let has_url = event["content"]["url"].is_string();
        self.contains_url.is_none_or(|wanted|wanted==has_url)
            && !self.not_types.iter().any(|pattern|matches_type(kind,pattern))
            && self.types.as_ref().is_none_or(|types|types.iter().any(|pattern|matches_type(kind,pattern)))
            && !self.not_senders.iter().any(|id|id==sender)
            && self.senders.as_ref().is_none_or(|ids|ids.iter().any(|id|id==sender))
            && !self.not_rooms.iter().any(|id|id==room)
            && self.rooms.as_ref().is_none_or(|ids|ids.iter().any(|id|id==room))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_anchors_and_does_not_reuse_characters() {
        assert!(matches_type("m.room.encrypted","m.*.enc*ed"));
        assert!(matches_type("m.room.encrypted","m.**"));
        assert!(!matches_type("other.m.room.encrypted","m.*"));
        assert!(!matches_type("abc","ab*bc"));
        assert!(!matches_type("m.room.name","m.room.name*abc"));
    }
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

pub(super) async fn sync_options(app: &App,session: &Session,raw: Option<&str>) -> Result<Options> {
    let Some(raw) = raw else { return Ok(Options::default()); };
    if raw.starts_with('{') {
        return parse(&serde_json::from_str(raw).map_err(|_|invalid())?);
    }
    let (_,entries) = load(app,&session.user).await?;
    parse(entries.get(raw).ok_or_else(missing)?)
}

pub(super) async fn create(State(app): State<Arc<App>>,headers: HeaderMap,Path(user): Path<String>,Json(body): Json<Value>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    authorize(&app,&session,&user)?;
    parse(&body)?;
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