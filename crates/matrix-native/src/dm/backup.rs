//! Bounded local key backups. Session data is opaque to the server.
use super::*;
use axum::{extract::OriginalUri, routing::MethodRouter};
use ruma_common::RoomId;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Default,Deserialize,Serialize)]
struct Store { next: u64, current: Option<String>, versions: BTreeMap<String,Backup> }
#[derive(Deserialize,Serialize)]
struct Backup { algorithm: String, auth_data: Value, etag: u64, rooms: BTreeMap<String,BTreeMap<String,RoomKey>> }
#[derive(Clone,PartialEq,Deserialize,Serialize)]
struct RoomKey { first_message_index: u64, forwarded_count: u64, is_verified: bool, session_data: Value }
#[derive(Deserialize)]
struct Version { algorithm: String, auth_data: Value, version: Option<String> }
#[derive(Deserialize)]
struct AtVersion { version: String }

fn missing() -> Error { Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Backup or key not found") }
fn partition(user: &str) -> String { format!("backup#{user}") }

async fn load(app: &App,user: &str) -> Result<(Option<String>,Store)> {
    let Some(row) = app.read(&partition(user),"state").await? else { return Ok((None,Store::default())); };
    let data = text(&row,"json").ok_or_else(unavailable)?;
    Ok((Some(data.to_owned()),serde_json::from_str(data).map_err(|_|unavailable())?))
}

async fn mutate(app: &App,user: &str, mut apply: impl FnMut(&mut Store)->Result<Value>) -> Result<Json<Value>> {
    for attempt in 0..8 {
        let (old,mut store) = load(app,user).await?;
        let result = apply(&mut store)?;
        let encoded = serde_json::to_string(&store).map_err(|_|unavailable())?;
        if encoded.len()>250_000 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Local backup storage limit reached")); }
        if old.as_deref()==Some(&encoded) { return Ok(Json(result)); }
        let mut row = key(&partition(user),"state");
        row.insert("json".into(),string(encoded));
        let put = app.db().await.put_item().table_name(&app.table).set_item(Some(row));
        let put = if let Some(old) = old {
            put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old))
        } else { put.condition_expression("attribute_not_exists(pk)") };
        match put.send().await {
            Ok(_) => return Ok(Json(result)),
            Err(e) if e.as_service_error().is_some_and(|e|e.is_conditional_check_failed_exception()) => {
                tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
            },
            Err(_) => return Err(unavailable()),
        }
    }
    Err(unavailable())
}

impl Backup {
    fn summary(&self) -> Value { json!({"count":self.rooms.values().map(BTreeMap::len).sum::<usize>(),"etag":self.etag.to_string()}) }
}
fn validate_version(body: &Version) -> Result<()> {
    if !body.algorithm.starts_with("m.megolm_backup.") || body.algorithm.len()>128 || !body.auth_data.is_object() { return Err(invalid()); }
    Ok(())
}
async fn create(State(app): State<Arc<App>>,headers: HeaderMap,Json(body): Json<Version>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    validate_version(&body)?;
    mutate(&app,&session.user,|store|{
        if store.versions.len()>=8 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many backup versions")); }
        store.next = store.next.checked_add(1).ok_or_else(unavailable)?;
        let id = store.next.to_string();
        store.versions.insert(id.clone(),Backup {algorithm:body.algorithm.clone(),auth_data:body.auth_data.clone(),etag:0,rooms:BTreeMap::new()});
        store.current = Some(id.clone());
        Ok(json!({"version":id}))
    }).await
}
fn describe(store: &Store,id: Option<&str>) -> Result<Json<Value>> {
    let id = id.or(store.current.as_deref()).ok_or_else(missing)?;
    let backup = store.versions.get(id).ok_or_else(missing)?;
    let mut response = backup.summary();
    response["algorithm"] = json!(backup.algorithm);
    response["auth_data"] = backup.auth_data.clone();
    response["version"] = json!(id);
    Ok(Json(response))
}
async fn current(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    describe(&load(&app,&session.user).await?.1,None)
}
async fn version(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    describe(&load(&app,&session.user).await?.1,Some(&id))
}
async fn update(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>,Json(body): Json<Version>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    validate_version(&body)?;
    if body.version.as_ref().is_some_and(|version|version!=&id) { return Err(invalid()); }
    mutate(&app,&session.user,|store|{
        let backup = store.versions.get_mut(&id).ok_or_else(missing)?;
        if backup.algorithm!=body.algorithm { return Err(invalid()); }
        backup.auth_data = body.auth_data.clone();
        Ok(json!({}))
    }).await
}
async fn delete_version(State(app): State<Arc<App>>,headers: HeaderMap,Path(id): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    mutate(&app,&session.user,|store|{
        store.versions.remove(&id).ok_or_else(missing)?;
        if store.current.as_ref()==Some(&id) { store.current=None; }
        Ok(json!({}))
    }).await
}

enum Scope { All, Room(String), Key(String,String) }
fn scope(uri: &axum::http::Uri) -> Result<Scope> {
    let path = uri.path().split_once("/room_keys/keys").ok_or_else(invalid)?.1;
    if path.is_empty() { return Ok(Scope::All); }
    let mut parts = path.strip_prefix('/').ok_or_else(invalid)?.split('/');
    let room = urlencoding::decode(parts.next().ok_or_else(invalid)?).map_err(|_|invalid())?.into_owned();
    RoomId::parse(room.as_str()).map_err(|_|invalid())?;
    match parts.next() {
        None => Ok(Scope::Room(room)),
        Some(id) if parts.next().is_none() => {
            let id = urlencoding::decode(id).map_err(|_|invalid())?.into_owned();
            validate_id(&id)?;
            Ok(Scope::Key(room,id))
        },
        _ => Err(invalid()),
    }
}
fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len()>255 || id.chars().any(char::is_control) { Err(invalid()) } else { Ok(()) }
}
#[derive(Deserialize)]
struct RoomKeys { sessions: BTreeMap<String,RoomKey> }
#[derive(Deserialize)]
struct AllKeys { rooms: BTreeMap<String,RoomKeys> }

async fn get_keys(State(app): State<Arc<App>>,headers: HeaderMap,OriginalUri(uri): OriginalUri,Query(query): Query<AtVersion>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (_,store) = load(&app,&session.user).await?;
    let backup = store.versions.get(&query.version).ok_or_else(missing)?;
    Ok(Json(match scope(&uri)? {
        Scope::All => json!({"rooms":backup.rooms.iter().map(|(id,sessions)|(id,json!({"sessions":sessions}))).collect::<BTreeMap<_,_>>() }),
        Scope::Room(room) => json!({"sessions":backup.rooms.get(&room).cloned().unwrap_or_default()}),
        Scope::Key(room,id) => json!(backup.rooms.get(&room).and_then(|room|room.get(&id)).ok_or_else(missing)?),
    }))
}
fn preference(key: &RoomKey) -> (bool,u64,u64) { (!key.is_verified,key.first_message_index,key.forwarded_count) }

async fn put_keys(State(app): State<Arc<App>>,headers: HeaderMap,OriginalUri(uri): OriginalUri,Query(query): Query<AtVersion>,Json(body): Json<Value>) -> Result<Response> {
    let session = app.auth(&headers).await?;
    let upload: BTreeMap<String,RoomKeys> = match scope(&uri)? {
        Scope::All => serde_json::from_value::<AllKeys>(body).map_err(|_|invalid())?.rooms,
        Scope::Room(room) => BTreeMap::from([(room,serde_json::from_value(body).map_err(|_|invalid())?)]),
        Scope::Key(room,id) => BTreeMap::from([(room,RoomKeys{sessions:BTreeMap::from([(id,serde_json::from_value(body).map_err(|_|invalid())?)])})]),
    };
    for (room,keys) in &upload {
        RoomId::parse(room.as_str()).map_err(|_|invalid())?;
        for (id,key) in &keys.sessions {
            validate_id(id)?;
            if !key.session_data.is_object() { return Err(invalid()); }
        }
    }
    let result = mutate(&app,&session.user,|store|{
        if !store.versions.contains_key(&query.version) { return Err(missing()); }
        if store.current.as_deref()!=Some(&query.version) {
            return Ok(json!({"errcode":"M_WRONG_ROOM_KEYS_VERSION","error":"Backup is not current","current_version":store.current.as_deref().unwrap_or("")}));
        }
        let backup = store.versions.get_mut(&query.version).ok_or_else(missing)?;
        let mut changed = false;
        for (room,keys) in &upload {
            if keys.sessions.is_empty() { continue; }
            let sessions = backup.rooms.entry(room.clone()).or_default();
            for (id,key) in &keys.sessions {
                if sessions.get(id).is_none_or(|old| preference(key)<preference(old)) {
                    sessions.insert(id.clone(),key.clone());
                    changed = true;
                }
            }
        }
        if changed { backup.etag=backup.etag.checked_add(1).ok_or_else(unavailable)?; }
        Ok(backup.summary())
    }).await?;
    if result.0.get("errcode").is_some() { Ok((StatusCode::FORBIDDEN,result).into_response()) } else { Ok(result.into_response()) }
}
async fn delete_keys(State(app): State<Arc<App>>,headers: HeaderMap,OriginalUri(uri): OriginalUri,Query(query): Query<AtVersion>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let scope = scope(&uri)?;
    mutate(&app,&session.user,|store|{
        let backup = store.versions.get_mut(&query.version).ok_or_else(missing)?;
        let changed = match &scope {
            Scope::All => !std::mem::take(&mut backup.rooms).is_empty(),
            Scope::Room(room) => backup.rooms.remove(room).is_some(),
            Scope::Key(room,id) => {
                if let Some(sessions) = backup.rooms.get_mut(room) {
                    let removed = sessions.remove(id).is_some();
                    if sessions.is_empty() { backup.rooms.remove(room); }
                    removed
                } else { false }
            },
        };
        if changed { backup.etag=backup.etag.checked_add(1).ok_or_else(unavailable)?; }
        Ok(backup.summary())
    }).await
}

pub(super) fn routes() -> Router<Arc<App>> {
    let keys: MethodRouter<Arc<App>> = get(get_keys).put(put_keys).delete(delete_keys);
    Router::new().route("/room_keys/version",get(current).post(create))
        .route("/room_keys/version/{version}",get(version).put(update).delete(delete_version))
        .route("/room_keys/keys",keys.clone()).route("/room_keys/keys/{room}",keys.clone()).route("/room_keys/keys/{room}/{key}",keys)
}
