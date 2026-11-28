mod one_time;
mod cross_signing;
mod signatures;

use super::*;
use axum::routing::post;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Map;

pub(super) async fn head(app: &App) -> Result<u64> {
    app.read("device-directory","head").await?.map_or(Ok(0),|row| integer(&row,"seq").ok_or_else(unavailable))
}

pub(super) async fn counts(app: &App, session: &Session) -> Result<(usize, Vec<&'static str>)> {
    let state = one_time::upload(app,session,Map::new(),Map::new()).await?;
    Ok((state.count,state.unused_fallback))
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/keys/upload", post(upload))
        .route("/keys/query", post(query))
        .route("/keys/claim", post(one_time::claim))
        .route("/keys/device_signing/upload",post(cross_signing::upload))
        .route("/keys/signatures/upload",post(signatures::upload))
}

#[derive(Deserialize)]
struct Upload {
    device_keys: Option<Value>,
    #[serde(default)]
    one_time_keys: Map<String, Value>,
    #[serde(default)]
    fallback_keys: Map<String, Value>,
}

fn canonical_bytes(value: Map<String,Value>) -> Result<Vec<u8>> {
    let canonical = ruma_common::canonical_json::try_from_json_map(value).map_err(|_| invalid())?;
    serde_json::to_vec(&canonical).map_err(|_| invalid())
}

fn device_signature(value: &Value, user_id: &str, device: &str) -> Result<String> {
    let mut canonical = value.as_object().ok_or_else(invalid)?.clone();
    if value["user_id"] != user_id || value["device_id"] != device {
        return Err(invalid());
    }
    if !value["algorithms"].as_array().is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_string)) {
        return Err(invalid());
    }
    let signing_id = format!("ed25519:{device}");
    let curve_id = format!("curve25519:{device}");
    let decode = |value: &Value| STANDARD_NO_PAD.decode(value.as_str().ok_or_else(invalid)?).map_err(|_| invalid());
    let signing_bytes: [u8; 32] = decode(&value["keys"][&signing_id])?.try_into().map_err(|_| invalid())?;
    let curve_bytes: [u8; 32] = decode(&value["keys"][&curve_id])?.try_into().map_err(|_| invalid())?;
    if curve_bytes == [0; 32] { return Err(invalid()); }
    let signature = Signature::from_slice(&decode(&value["signatures"][user_id][&signing_id])?).map_err(|_| invalid())?;
    let key = VerifyingKey::from_bytes(&signing_bytes).map_err(|_| invalid())?;
    canonical.remove("unsigned");
    canonical.remove("signatures");
    let payload = canonical_bytes(canonical)?;
    key.verify_strict(&payload, &signature).map_err(|_| invalid())?;
    Ok(B64.encode(Sha256::digest(payload)))
}

async fn upload(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Upload>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if let Some(mut value) = body.device_keys {
        let user_id = app.user_id(&session.user);
        let payload_hash = device_signature(&value, &user_id, &session.device)?;
        let key_id = format!("ed25519:{}",session.device);
        let self_signature = value["signatures"][&user_id][&key_id].clone();
        value["signatures"] = json!({ (user_id): {(key_id): self_signature} });
        value.as_object_mut().ok_or_else(invalid)?.remove("unsigned");
        let pk = format!("device-keys#{}", session.user);
        let mut row = key(&pk, &session.device);
        row.insert("json".into(), string(value.to_string()));
        row.insert("payload_hash".into(), string(&payload_hash));
        let mut done = false;
        for attempt in 0..6 {
            if let Some(existing) = app.read(&pk,&session.device).await? {
                if text(&existing,"payload_hash") != Some(&payload_hash) {
                    return Err(Error(StatusCode::CONFLICT,"M_INVALID_PARAM","Device keys are already registered"));
                }
                done = true;
                break;
            }
            let old = head(&app).await?;
            let next = old.checked_add(1).ok_or_else(unavailable)?;
            let update = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
                .update_expression("SET seq = :next").expression_attribute_values(":next",number(next));
            let update = if old == 0 { update.condition_expression("attribute_not_exists(pk)") } else {
                update.condition_expression("seq = :old").expression_attribute_values(":old",number(old))
            }.build().map_err(|_| unavailable())?;
            let put = Put::builder().table_name(&app.table).set_item(Some(row.clone())).condition_expression("attribute_not_exists(pk)")
                .build().map_err(|_| unavailable())?;
            if app.db().await.transact_write_items()
                .transact_items(TransactWriteItem::builder().update(update).build())
                .transact_items(TransactWriteItem::builder().put(put).build()).send().await.is_ok() {
                done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
        }
        if !done { return Err(unavailable()); }
    }
    let state = one_time::upload(&app, &session, body.one_time_keys,body.fallback_keys).await?;
    Ok(Json(json!({"one_time_key_counts":{"signed_curve25519":state.count}})))
}

#[derive(Deserialize)]
struct QueryKeys { device_keys: HashMap<String, Vec<String>> }

async fn query(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<QueryKeys>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if body.device_keys.len() > 16 || body.device_keys.values().any(|ids| ids.len() > 32) { return Err(invalid()); }
    let peers = rooms::key_peers(&app,&session.user).await?;
    let mut response = Map::new();
    let mut masters = Map::new();
    let mut self_signing = Map::new();
    let mut user_signing = Map::new();
    for (user_id, ids) in body.device_keys {
        let id = ruma_common::UserId::parse(user_id.as_str()).map_err(|_|invalid())?;
        let user = rooms::account_localpart(&app,&id)?;
        if !peers.contains(user) { continue; }
        let identity = cross_signing::read(&app,user).await?.map(|(_,keys)|keys).unwrap_or_default();
        let pk = format!("device-keys#{user}");
        let mut devices = Map::new();
        let too_many = || Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many test devices");
        let mut rows = Vec::new();
        if ids.is_empty() {
            let mut next = None;
            loop {
                let page = app.db().await.query().table_name(&app.table).consistent_read(true)
                    .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(&pk))
                    .limit(33).set_exclusive_start_key(next).send().await.map_err(|_| unavailable())?;
                for row in page.items.unwrap_or_default() {
                    let id = text(&row,"sk").ok_or_else(unavailable)?;
                    if !app.device_revoked(user,id).await? { rows.push(row); }
                }
                if rows.len()>32 { return Err(too_many()); }
                next = page.last_evaluated_key.filter(|key|!key.is_empty());
                if next.is_none() { break; }
            }
        } else {
            for id in ids {
                if id.is_empty() || id.len() > 64 { return Err(invalid()); }
                if let Some(row) = app.read(&pk,&id).await? { rows.push(row); }
            }
        }
        let device_profiles = format!("devices#{user}");
        for row in &rows {
            let id = text(row,"sk").ok_or_else(unavailable)?;
            let mut value = serde_json::from_str(text(row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())?;
            signatures::add_device(&app,user,id,&mut value,&identity).await?;
            if let Some(device) = app.read(&device_profiles,id).await? {
                if device.contains_key("revoked_at") { continue; }
                if let Some(name) = text(&device,"display_name") {
                    value["unsigned"]["device_display_name"] = json!(name);
                }
            }
            devices.insert(id.to_owned(), value);
        }
        if let Some(mut master) = identity.master_key {
            signatures::add_master(&app,&session.user,user,&mut master,&devices).await?;
            masters.insert(user_id.clone(),master);
        }
        if let Some(key) = identity.self_signing_key { self_signing.insert(user_id.clone(),key); }
        if user==session.user {
            if let Some(key) = identity.user_signing_key { user_signing.insert(user_id.clone(),key); }
        }
        response.insert(user_id, Value::Object(devices));
    }
    // Gathering signed keys can span multiple storage reads. Recheck shared
    // room access before returning any peer material, including cross-signing.
    if !response.is_empty() {
        let live = rooms::key_peers(&app,&session.user).await?.iter().map(|user|app.user_id(user)).collect::<std::collections::BTreeSet<_>>();
        for keys in [&mut response,&mut masters,&mut self_signing,&mut user_signing] {
            keys.retain(|user,_|live.contains(user));
        }
    }
    app.auth(&headers).await?;
    Ok(Json(json!({"device_keys":response,"failures":{},"master_keys":masters,"self_signing_keys":self_signing,"user_signing_keys":user_signing})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_canonical_json_sorts_recursively_and_rejects_non_integer_numbers() {
        let object = json!({"z":{"b":2,"a":1},"a":"héllo"});
        assert_eq!(canonical_bytes(object.as_object().unwrap().clone()).ok().unwrap(),
            "{\"a\":\"héllo\",\"z\":{\"a\":1,\"b\":2}}".as_bytes());
        for value in [json!(1.5),json!(9_007_199_254_740_992u64)] {
            assert!(canonical_bytes(Map::from_iter([(String::from("key"), value)])).is_err());
        }
    }
}
