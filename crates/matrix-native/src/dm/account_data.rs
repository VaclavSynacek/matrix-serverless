use super::*;
use ruma_common::{RoomId, UserId};
use serde::Serialize;
use std::collections::BTreeMap;

const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 240_000;

#[derive(Deserialize,Serialize)]
struct Entry { seq: u64, content: Value }

#[derive(Default,Deserialize,Serialize)]
pub(super) struct Snapshot {
    pub seq: u64,
    global: BTreeMap<String,Entry>,
    rooms: BTreeMap<String,BTreeMap<String,Entry>>,
}

fn partition(user: &str) -> String { format!("account-data#{user}") }

async fn read(app: &App,user: &str) -> Result<Option<(String,Snapshot)>> {
    app.read(&partition(user),"data").await?.map(|row|{
        let encoded = text(&row,"json").ok_or_else(unavailable)?.to_owned();
        let data = serde_json::from_str(&encoded).map_err(|_|unavailable())?;
        Ok((encoded,data))
    }).transpose()
}

pub(super) async fn snapshot(app: &App,user: &str) -> Result<Snapshot> {
    Ok(read(app,user).await?.map(|(_,snapshot)|snapshot).unwrap_or_default())
}

impl Snapshot {
    fn event_list(entries: &BTreeMap<String,Entry>, since: u64) -> Vec<Value> {
        entries.iter().filter(|(_,entry)|entry.seq>since).map(|(event_type,entry)|json!({"type":event_type,"content":entry.content})).collect()
    }
    pub fn allows_invite(&self,state: &[Value]) -> bool {
        let inviter = state.iter().find(|event|event["type"]=="m.room.member" && event["content"]["membership"]=="invite")
            .and_then(|event|event["sender"].as_str());
        !inviter.is_some_and(|user|self.ignores(user))
    }
    pub fn allows_timeline_event(&self,event: &Value) -> bool {
        event.get("state_key").is_some() || event["sender"].as_str().is_none_or(|sender|!self.ignores(sender))
    }
    pub fn filter_timeline(&self,rooms: &mut serde_json::Map<String,Value>) {
        for room in rooms.values_mut() {
            if let Some(events) = room["timeline"]["events"].as_array_mut() {
                events.retain(|event|self.allows_timeline_event(event));
            }
        }
    }
    fn ignores(&self,user: &str) -> bool {
        self.global.get("m.ignored_user_list").and_then(|entry|entry.content["ignored_users"].as_object())
            .is_some_and(|users|users.contains_key(user))
    }
    pub fn tags(&self,room: &str) -> Option<&serde_json::Map<String,Value>> {
        self.rooms.get(room)?.get("m.tag")?.content["tags"].as_object()
    }
    pub fn direct_rooms(&self) -> std::collections::BTreeSet<&str> {
        self.global.get("m.direct").and_then(|entry|entry.content.as_object()).into_iter()
            .flat_map(|users|users.values()).filter_map(Value::as_array).flatten().filter_map(Value::as_str).collect()
    }
    pub(super) fn push_rules(&self) -> Option<&Value> { self.global.get("m.push_rules").map(|entry| &entry.content) }
    pub fn global_events(&self,since: u64) -> Vec<Value> { Self::event_list(&self.global,since) }
    pub fn room_events(&self,room: &str,since: u64) -> Vec<Value> {
        self.rooms.get(room).map_or_else(Vec::new,|entries|Self::event_list(entries,since))
    }
    pub fn add_to_sync(&self, since: u64, joined: &mut serde_json::Map<String,Value>, authorized: impl Fn(&str)->bool) -> Value {
        for (room,entries) in &self.rooms {
            if !authorized(room) { continue; }
            let events = Self::event_list(entries,since);
            if events.is_empty() { continue; }
            let value = joined.entry(room.clone()).or_insert_with(||json!({}));
            if let Some(existing) = value["account_data"]["events"].as_array_mut() { existing.extend(events); }
            else { value["account_data"] = json!({"events":events}); }
        }
        json!({"events":Self::event_list(&self.global,since)})
    }
}

async fn authorize(app: &App, headers: &HeaderMap, user: &str, room: Option<&str>, kind: &str) -> Result<Session> {
    let session = app.auth(headers).await?;
    let id = UserId::parse(user).map_err(|_|invalid())?;
    if app.user_id(&session.user) != id.as_str() { return Err(forbidden()); }
    if kind.is_empty() || kind.len()>255 || kind.chars().any(char::is_control) { return Err(invalid()); }
    if let Some(room) = room { rooms::authorized_partition(app,&session,room).await?; }
    Ok(session)
}

async fn get(app: &App,headers: &HeaderMap,user: &str,room: Option<&str>,kind: &str) -> Result<Json<Value>> {
    let session = authorize(app,headers,user,room,kind).await?;
    if let Some(room) = room.filter(|_|kind=="m.fully_read") { return receipts::fully_read(app,&session,room).await; }
    let data = snapshot(app,&session.user).await?;
    let value = match room {
        Some(room) => data.rooms.get(room).and_then(|types|types.get(kind)),
        None => data.global.get(kind),
    }.ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","No such account data"))?;
    Ok(Json(value.content.clone()))
}

async fn put(app: &App,headers: &HeaderMap,user: &str,room: Option<&str>,kind: &str,content: Value) -> Result<Json<Value>> {
    if !content.is_object() || kind == "m.fully_read" || kind == "m.push_rules" || kind == "m.tag" { return Err(invalid()); }
    change(app,headers,user,room,kind,|_|Ok(content.clone())).await
}

pub(super) async fn change(app: &App,headers: &HeaderMap,user: &str,room: Option<&str>,kind: &str,edit: impl Fn(Option<&Value>)->Result<Value>) -> Result<Json<Value>> {
    let session = authorize(app,headers,user,room,kind).await?;
    for attempt in 0..6 {
        let (old,mut data) = read(app,&session.user).await?.map_or((None,Snapshot::default()),|(raw,data)|(Some(raw),data));
        let previous = match room {
            Some(room) => data.rooms.get(room).and_then(|entries|entries.get(kind)),
            None => data.global.get(kind),
        }.map(|entry|&entry.content);
        let content = edit(previous)?;
        if previous==Some(&content) { return Ok(Json(json!({}))); }
        data.seq = data.seq.checked_add(1).ok_or_else(unavailable)?;
        let entry = Entry {seq:data.seq,content};
        match room {
            None => {data.global.insert(kind.to_owned(),entry);},
            Some(room) => {data.rooms.entry(room.to_owned()).or_default().insert(kind.to_owned(),entry);},
        }
        let encoded = serde_json::to_string(&data).map_err(|_|unavailable())?;
        if data.rooms.values().map(BTreeMap::len).sum::<usize>()+data.global.len()>MAX_ENTRIES || encoded.len()>MAX_BYTES {
            return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Account data limit reached"));
        }
        let mut row = key(&partition(&session.user),"data");
        row.insert("json".into(),string(encoded));
        let put = Put::builder().table_name(&app.table).set_item(Some(row));
        let put = match old {
            Some(old) => put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old)),
            None => put.condition_expression("attribute_not_exists(pk)"),
        }.build().map_err(|_|unavailable())?;
        let mut transaction = app.db().await.transact_write_items().transact_items(TransactWriteItem::builder().put(put).build());
        if let Some(room) = room.filter(|room| *room!=app.room_id()) {
            let room_id = RoomId::parse(room).map_err(|_|invalid())?;
            transaction = transaction.transact_items(rooms::membership_check(app,&room_id,&session.user)?);
        }
        if transaction.send().await.is_ok() { return Ok(Json(json!({}))); }
        authorize(app,headers,user,room,kind).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

pub(super) async fn get_tags(State(app): State<Arc<App>>,headers: HeaderMap,Path((user,room)): Path<(String,String)>) -> Result<Json<Value>> {
    let session = authorize(&app,&headers,&user,Some(&room),"m.tag").await?;
    let data = snapshot(&app,&session.user).await?;
    Ok(Json(json!({"tags":data.tags(&room).cloned().unwrap_or_default()})))
}

async fn change_tag(app: &App,headers: &HeaderMap,user: &str,room: &str,tag: &str,content: Option<Value>) -> Result<Json<Value>> {
    if tag.is_empty() || tag.len()>255 || tag.chars().any(char::is_control) { return Err(invalid()); }
    change(app,headers,user,Some(room),"m.tag",|old| {
        let mut tags = old.and_then(|value|value["tags"].as_object()).cloned().unwrap_or_default();
        if let Some(content) = &content { tags.insert(tag.into(),content.clone()); }
        else { tags.remove(tag); }
        Ok(json!({"tags":tags}))
    }).await
}

pub(super) async fn set_tag(State(app): State<Arc<App>>,headers: HeaderMap,Path((user,room,tag)): Path<(String,String,String)>,Json(content): Json<Value>) -> Result<Json<Value>> {
    if !content.is_object() || content.get("order").is_some_and(|value|!value.as_f64().is_some_and(|order|(0.0..=1.0).contains(&order))) { return Err(invalid()); }
    change_tag(&app,&headers,&user,&room,&tag,Some(content)).await
}

pub(super) async fn delete_tag(State(app): State<Arc<App>>,headers: HeaderMap,Path((user,room,tag)): Path<(String,String,String)>) -> Result<Json<Value>> {
    change_tag(&app,&headers,&user,&room,&tag,None).await
}

pub(super) async fn get_global(State(app): State<Arc<App>>, headers: HeaderMap, Path((user,kind)): Path<(String,String)>) -> Result<Json<Value>> {
    get(&app,&headers,&user,None,&kind).await
}
pub(super) async fn set_global(State(app): State<Arc<App>>, headers: HeaderMap, Path((user,kind)): Path<(String,String)>, Json(content): Json<Value>) -> Result<Json<Value>> {
    put(&app,&headers,&user,None,&kind,content).await
}
pub(super) async fn get_room(State(app): State<Arc<App>>, headers: HeaderMap, Path((user,room,kind)): Path<(String,String,String)>) -> Result<Json<Value>> {
    get(&app,&headers,&user,Some(&room),&kind).await
}
pub(super) async fn set_room(State(app): State<Arc<App>>, headers: HeaderMap, Path((user,room,kind)): Path<(String,String,String)>, Json(content): Json<Value>) -> Result<Json<Value>> {
    put(&app,&headers,&user,Some(&room),&kind,content).await
}
