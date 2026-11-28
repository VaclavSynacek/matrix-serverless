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

async fn replace(app: &App, user: &str, device: &str, old: Option<u64>, pool: &Pool, fallback: &FallbackPool) -> Result<bool> {
    let json = serde_json::to_string(pool).map_err(|_| unavailable())?;
    if json.len() > 300_000 { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Test key pool byte limit reached")); }
    let mut item = key(&partition(user),device);
    item.insert("json".into(),string(json));
    item.insert("fallback".into(),string(serde_json::to_string(fallback).map_err(|_|unavailable())?));
    item.insert("revision".into(),number(old.unwrap_or(0).checked_add(1).ok_or_else(unavailable)?));
    let put = Put::builder().table_name(&app.table).set_item(Some(item));
    let put = match old {
        Some(rev) => put.condition_expression("revision = :revision").expression_attribute_values(":revision",number(rev)),
        None => put.condition_expression("attribute_not_exists(pk)"),
    }.build().map_err(|_|unavailable())?;
    let device_active = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table)
        .set_key(Some(key(&format!("devices#{user}"),device)))
        .condition_expression("attribute_not_exists(revoked_at)").build().map_err(|_|unavailable())?;
    let write = app.db().await.transact_write_items()
        .transact_items(TransactWriteItem::builder().put(put).build())
        .transact_items(TransactWriteItem::builder().condition_check(device_active).build());
    match write.send().await {
        Ok(_) => Ok(true),
        Err(err) if err.as_service_error().and_then(|e| match e {
            aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError::TransactionCanceledException(details) => Some(details),
            _ => None,
        }).is_some_and(|e| {
            let reasons=e.cancellation_reasons();
            !reasons.is_empty() && reasons.iter().all(|r| matches!(r.code(),None | Some("None" | "ConditionalCheckFailed" | "TransactionConflict")))
        }) => Ok(false),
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
        if app.device_revoked(&session.user,&session.device).await? { return Err(unknown_token()); }
        let (rev,mut pool,mut fallback) = load(app,&pk,&session.device).await?;
        let mut changed = false;
        for (id,value) in &keys {
            use std::collections::btree_map::Entry;
            match pool.entry(id.clone()) {
                Entry::Vacant(entry) => { entry.insert(Some(value.clone())); changed = true; },
                Entry::Occupied(entry) if entry.get().as_ref().is_some_and(|prior| prior != value) => return Err(invalid()),
                // An id that was claimed is never made available by an upload retry.
                Entry::Occupied(_) => (),
            }
        }
        for (id,value) in &fallback_keys {
            // Upload separates the two key maps. Clients can reuse a label
            // across maps; a claim still selects an available one-time key first.
            if let Some(current) = fallback.active.as_ref().filter(|key|key.id==*id) {
                if current.key!=*value { return Err(invalid()); }
            } else if !fallback.retired.contains(id) {
                if let Some(old) = fallback.active.take() { fallback.retired.insert(old.id); }
                fallback.active = Some(Fallback {id:id.clone(),key:value.clone(),used:false});
                changed = true;
            }
        }
        if pool.len()+fallback.retired.len() > MAX_KEYS { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Test key pool limit reached")); }
        if !changed || replace(app,&session.user,&session.device,rev,&pool,&fallback).await? { return Ok(key_state(&pool,&fallback)); }
    }
    Err(unavailable())
}

async fn consume(app: &App, user: &str, device: &str) -> Result<Option<(String,Value)>> {
    let pk = partition(user);
    for _ in 0..6 {
        if app.device_revoked(user,device).await? { return Ok(None); }
        let (rev,mut pool,mut fallback) = load(app,&pk,device).await?;
        let claimed = if let Some((id,key)) = pool.iter_mut().find(|(_,key)| key.is_some()) {
            (id.clone(),key.take().ok_or_else(unavailable)?)
        } else if let Some(key) = &mut fallback.active {
            let claimed = (key.id.clone(),key.key.clone());
            if key.used { return Ok((!app.device_revoked(user,device).await?).then_some(claimed)); }
            key.used = true;
            claimed
        } else { return Ok(None); };
        if replace(app,user,device,rev,&pool,&fallback).await? { return Ok(Some(claimed)); }
    }
    Err(unavailable())
}

#[derive(Deserialize)]
pub(super) struct Claim { one_time_keys: HashMap<String,HashMap<String,String>> }

pub(super) async fn claim(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Claim>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if body.one_time_keys.len() > 10 { return Err(invalid()); }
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
            if requests.len() > 32 { return Err(invalid()); }
        }
    }
    let mut claimed = Vec::new();
    for (user,device) in requests {
        if let Some((id,value)) = consume(&app,&user,&device).await? { claimed.push((user,device,id,value)); }
    }
    let mut response = json!({});
    if !claimed.is_empty() {
        // Claims consume keys before the response. If access changed during
        // the batch, discard those keys rather than returning or reusing them.
        let live = rooms::key_peers(&app,&session.user).await?;
        for (user,device,id,value) in claimed {
            if live.contains(&user) && !app.device_revoked(&user,&device).await? {
                response[app.user_id(&user)][device][id] = value;
            }
        }
    }
    app.auth(&headers).await?;
    Ok(Json(json!({"one_time_keys":response,"failures":{}})))
}
