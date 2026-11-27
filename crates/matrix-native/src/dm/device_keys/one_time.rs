use super::*;
use std::collections::BTreeMap;

const MAX_KEYS: usize = 1024;
const ALG: &str = "signed_curve25519";
type Pool = BTreeMap<String, Option<Value>>;

#[derive(Default,Deserialize,serde::Serialize)]
struct FallbackPool {
    active: Option<Fallback>,
    retired: std::collections::BTreeSet<String>,
}
#[derive(Deserialize,serde::Serialize)]
struct Fallback { id: String, key: Value, used: bool }

pub(super) struct KeyState { pub count: usize, pub unused_fallback: Vec<&'static str> }

fn key_state(pool: &Pool, fallback: &FallbackPool) -> KeyState {
    KeyState {
        count: pool.values().filter(|v| v.is_some()).count(),
        unused_fallback: if fallback.active.as_ref().is_some_and(|key| !key.used) { vec![ALG] } else { vec![] },
    }
}

fn partition(user: &str) -> String { format!("one-time#{user}") }
fn signed_key(value: &Value, user: &str, device: &str, identity: &Value, fallback: bool) -> Result<()> {
    let id = format!("ed25519:{device}");
    let decode = |v: &Value| STANDARD_NO_PAD.decode(v.as_str().ok_or_else(invalid)?).map_err(|_| invalid());
    let identity: [u8; 32] = decode(&identity["keys"][&id])?.try_into().map_err(|_| invalid())?;
    let signature = Signature::from_slice(&decode(&value["signatures"][user][&id])?).map_err(|_| invalid())?;
    let mut payload = value.as_object().ok_or_else(invalid)?.clone();
    let curve: [u8; 32] = decode(&value["key"])?.try_into().map_err(|_| invalid())?;
    if curve == [0; 32] || payload.keys().any(|k| !matches!(k.as_str(), "key" | "signatures" | "fallback"))
        || (fallback && value["fallback"] != true) || (!fallback && payload.contains_key("fallback")) { return Err(invalid()); }
    payload.remove("signatures");
    let encoded = canonical_bytes(payload)?;
    VerifyingKey::from_bytes(&identity).map_err(|_| invalid())?.verify_strict(&encoded, &signature).map_err(|_| invalid())
}

async fn load(app: &App, pk: &str, device: &str) -> Result<(Option<u64>, Pool, FallbackPool)> {
    let Some(row) = app.read(pk,device).await? else { return Ok((None,Pool::new(),FallbackPool::default())); };
    let revision = integer(&row,"revision").ok_or_else(unavailable)?;
    let pool = serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())?;
    let fallback = text(&row,"fallback").map(serde_json::from_str).transpose().map_err(|_|unavailable())?.unwrap_or_default();
    Ok((Some(revision),pool,fallback))
}

async fn replace(app: &App, pk: &str, device: &str, old: Option<u64>, pool: &Pool, fallback: &FallbackPool) -> Result<bool> {
    let json = serde_json::to_string(pool).map_err(|_| unavailable())?;
    if json.len() > 300_000 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Test key pool byte limit reached")); }
    let mut item = key(pk,device);
    item.insert("json".into(),string(json));
    item.insert("fallback".into(),string(serde_json::to_string(fallback).map_err(|_|unavailable())?));
    item.insert("revision".into(),number(old.unwrap_or(0).checked_add(1).ok_or_else(unavailable)?));
    let req = app.db().await.put_item().table_name(&app.table).set_item(Some(item));
    let req = match old {
        Some(rev) => req.condition_expression("revision = :revision").expression_attribute_values(":revision",number(rev)),
        None => req.condition_expression("attribute_not_exists(pk)"),
    };
    match req.send().await {
        Ok(_) => Ok(true),
        Err(err) if err.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

pub(super) async fn upload(app: &App, session: &Session, mut keys: Map<String,Value>, mut fallback_keys: Map<String,Value>) -> Result<KeyState> {
    if keys.len() > 64 || fallback_keys.len() > 1 { return Err(invalid()); }
    if !keys.is_empty() || !fallback_keys.is_empty() {
        let pk = format!("device-keys#{}",session.user);
        let row = app.read(&pk,&session.device).await?.ok_or_else(invalid)?;
        let identity = serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())?;
        let user_id = app.user_id(&session.user);
        let signature_id = format!("ed25519:{}", session.device);
        for (id,value,fallback) in keys.iter_mut().map(|(id,value)|(id,value,false)).chain(fallback_keys.iter_mut().map(|(id,value)|(id,value,true))) {
            if !id.strip_prefix("signed_curve25519:").is_some_and(|id| !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_graphic())) { return Err(invalid()); }
            signed_key(value,&user_id,&session.device,&identity,fallback)?;
            let signature = value["signatures"][&user_id][&signature_id].clone();
            value["signatures"] = json!({ (user_id.clone()): {(signature_id.clone()): signature} });
        }
    }
    let pk = partition(&session.user);
    for _ in 0..6 {
        let (rev,mut pool,mut fallback) = load(app,&pk,&session.device).await?;
        let mut changed = false;
        for (id,value) in &keys {
            if fallback_keys.contains_key(id) || fallback.retired.contains(id) || fallback.active.as_ref().is_some_and(|key|key.id==*id) { return Err(invalid()); }
            use std::collections::btree_map::Entry;
            match pool.entry(id.clone()) {
                Entry::Vacant(entry) => { entry.insert(Some(value.clone())); changed = true; },
                Entry::Occupied(entry) if entry.get().as_ref().is_some_and(|prior| prior != value) => return Err(invalid()),
                // An id that was claimed is never made available by an upload retry.
                Entry::Occupied(_) => (),
            }
        }
        for (id,value) in &fallback_keys {
            if pool.contains_key(id) { return Err(invalid()); }
            if let Some(current) = fallback.active.as_ref().filter(|key|key.id==*id) {
                if current.key!=*value { return Err(invalid()); }
            } else if !fallback.retired.contains(id) {
                if let Some(old) = fallback.active.take() { fallback.retired.insert(old.id); }
                fallback.active = Some(Fallback {id:id.clone(),key:value.clone(),used:false});
                changed = true;
            }
        }
        if pool.len()+fallback.retired.len() > MAX_KEYS { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Test key pool limit reached")); }
        if !changed || replace(app,&pk,&session.device,rev,&pool,&fallback).await? { return Ok(key_state(&pool,&fallback)); }
    }
    Err(unavailable())
}

async fn consume(app: &App, user: &str, device: &str) -> Result<Option<(String,Value)>> {
    let pk = partition(user);
    for _ in 0..6 {
        let (rev,mut pool,mut fallback) = load(app,&pk,device).await?;
        let claimed = if let Some((id,key)) = pool.iter_mut().find(|(_,key)| key.is_some()) {
            (id.clone(),key.take().ok_or_else(unavailable)?)
        } else if let Some(key) = &mut fallback.active {
            let claimed = (key.id.clone(),key.key.clone());
            if key.used { return Ok(Some(claimed)); }
            key.used = true;
            claimed
        } else { return Ok(None); };
        if replace(app,&pk,device,rev,&pool,&fallback).await? { return Ok(Some(claimed)); }
    }
    Err(unavailable())
}

#[derive(Deserialize)]
pub(super) struct Claim { one_time_keys: HashMap<String,HashMap<String,String>> }

pub(super) async fn claim(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Claim>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if body.one_time_keys.len() > 8 { return Err(invalid()); }
    let peers = rooms::key_peers(&app,&session.user).await?;
    let mut requests = Vec::new();
    for (user_id, devices) in body.one_time_keys {
        let id = ruma_common::UserId::parse(user_id.as_str()).map_err(|_|invalid())?;
        let user = rooms::account_localpart(&app,&id)?;
        if !peers.contains(user) { continue; }
        if devices.len() > 8 { return Err(invalid()); }
        for (device,algorithm) in devices {
            if device.is_empty() || device.len() > 64 || algorithm != ALG { return Err(invalid()); }
            requests.push((user.to_owned(),device));
            if requests.len() > 16 { return Err(invalid()); }
        }
    }
    let mut response = json!({});
    for (user,device) in requests {
        if let Some((id,value)) = consume(&app,&user,&device).await? {
            response[app.user_id(&user)][device][id] = value;
        }
    }
    Ok(Json(json!({"one_time_keys":response,"failures":{}})))
}
