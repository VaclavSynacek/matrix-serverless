//! Stores verification signatures separately from immutable device identities.
use super::*;
use serde::Serialize;

#[derive(Deserialize,Serialize)]
struct Stored { target_hash: String, signatures: Map<String,Value> }

fn bucket(signer: &str) -> String { format!("key-signatures#{signer}") }
fn master_slot(target: &str) -> String { format!("master#{target}") }
fn device_slot(device: &str) -> String { format!("device#{device}") }

fn payload(value: &Value) -> Result<Vec<u8>> {
    let mut body = value.as_object().ok_or_else(invalid)?.clone();
    body.remove("signatures");
    body.remove("unsigned");
    canonical_bytes(body)
}
fn hash(bytes: &[u8]) -> String { B64.encode(Sha256::digest(bytes)) }
fn public(value: &Value) -> Result<VerifyingKey> {
    let bytes: [u8;32] = STANDARD_NO_PAD.decode(value.as_str().ok_or_else(invalid)?).map_err(|_|invalid())?.try_into().map_err(|_|invalid())?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_|invalid())?;
    if key.is_weak() { return Err(invalid()); }
    Ok(key)
}
fn cross_public(value: Option<&Value>) -> Result<(String,VerifyingKey)> {
    let keys = value.and_then(|v|v["keys"].as_object()).ok_or_else(invalid)?;
    let (id,key) = keys.iter().next().ok_or_else(invalid)?;
    Ok((id.clone(),public(key)?))
}
async fn device(app: &App,user: &str,id: &str) -> Result<Value> {
    let row = app.read(&format!("device-keys#{user}"),id).await?.ok_or_else(invalid)?;
    serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())
}

async fn persist(app: &App,signer: &str,slot: &str,target_hash: &str,signing_id: &str,signature: Value) -> Result<()> {
    let pk = bucket(signer);
    for attempt in 0..6 {
        let existing = app.read(&pk,slot).await?;
        let raw = existing.as_ref().and_then(|row|text(row,"json"));
        let mut data = match raw {
            Some(raw) => serde_json::from_str::<Stored>(raw).map_err(|_|unavailable())?,
            None => Stored {target_hash:target_hash.into(),signatures:Map::new()},
        };
        if data.target_hash!=target_hash { data = Stored {target_hash:target_hash.into(),signatures:Map::new()}; }
        if data.signatures.get(signing_id)==Some(&signature) { return Ok(()); }
        if !data.signatures.contains_key(signing_id) && data.signatures.len()>=32 { return Err(invalid()); }
        data.signatures.insert(signing_id.to_owned(),signature.clone());
        let mut item = key(&pk,slot);
        item.insert("json".into(),string(serde_json::to_string(&data).map_err(|_|unavailable())?));
        let put = Put::builder().table_name(&app.table).set_item(Some(item));
        let put = match raw {
            Some(raw) => put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(raw)),
            None => put.condition_expression("attribute_not_exists(pk)"),
        }.build().map_err(|_|unavailable())?;
        let directory = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
            .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
        if app.db().await.transact_write_items().transact_items(TransactWriteItem::builder().put(put).build())
            .transact_items(TransactWriteItem::builder().update(directory).build()).send().await.is_ok() { return Ok(()); }
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}

async fn process(app: &App,session: &Session,target: &str,key_id: &str,submitted: &Value) -> Result<()> {
    let identity = cross_signing::read(app,&session.user).await?.map(|(_,id)|id).unwrap_or_default();
    let target_identity = if target == session.user { identity.clone() }
        else { cross_signing::read(app,target).await?.map(|(_,id)|id).unwrap_or_default() };
    let master = target_identity.master_key.as_ref().filter(|key|key["keys"][format!("ed25519:{key_id}")]==key_id);
    let (stored,slot,signing_id,verifier) = if let Some(master) = master {
        let (id,verifier) = if target==session.user {
            let id = format!("ed25519:{}",session.device);
            let key = device(app,&session.user,&session.device).await?;
            let verifier = public(&key["keys"][&id])?;
            (id,verifier)
        } else { cross_public(identity.user_signing_key.as_ref())? };
        (master.clone(),master_slot(target),id,verifier)
    } else if target==session.user {
        let (id,verifier) = cross_public(identity.self_signing_key.as_ref())?;
        (device(app,target,key_id).await?,device_slot(key_id),id,verifier)
    } else { return Err(invalid()); };
    let expected = payload(&stored)?;
    if payload(submitted)?!=expected { return Err(invalid()); }
    let signature = submitted["signatures"][app.user_id(&session.user)][&signing_id].clone();
    verify(&verifier,&expected,&signature)?;
    persist(app,&session.user,&slot,&hash(&expected),&signing_id,signature).await
}
fn verify(key: &VerifyingKey,bytes: &[u8],signature: &Value) -> Result<()> {
    let raw = STANDARD_NO_PAD.decode(signature.as_str().ok_or_else(invalid)?).map_err(|_|invalid())?;
    let sig = Signature::from_slice(&raw).map_err(|_|invalid())?;
    key.verify_strict(bytes,&sig).map_err(|_|invalid())
}

pub(super) async fn upload(State(app): State<Arc<App>>,headers: HeaderMap,Json(body): Json<HashMap<String,HashMap<String,Value>>>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if body.len()>16 || body.values().map(HashMap::len).sum::<usize>()>32 { return Err(invalid()); }
    let peers = rooms::joined_key_peers(&app,&session.user).await?;
    let mut failures = json!({});
    for (mxid,keys) in body {
        let id = ruma_common::UserId::parse(mxid.as_str()).map_err(|_|invalid())?;
        let target = rooms::account_localpart(&app,&id)?;
        for (id,value) in keys {
            let result = if !peers.contains(target) || id.is_empty() || id.len()>128 { Err(invalid()) }
                else { process(&app,&session,target,&id,&value).await };
            if let Err(e) = result {
                if e.0.is_server_error() { return Err(e); }
                failures[&mxid][&id] = json!({"errcode":"M_INVALID_SIGNATURE","error":"Signature does not match the stored key"});
            }
        }
    }
    Ok(Json(json!({"failures":failures})))
}

async fn overlay(app: &App,signer: &str,slot: &str,key: &mut Value,eligible: Vec<(String,VerifyingKey)>) -> Result<()> {
    if eligible.is_empty() { return Ok(()); }
    let Some(row) = app.read(&bucket(signer),slot).await? else { return Ok(()); };
    let data: Stored = serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())?;
    let bytes = payload(key)?;
    if data.target_hash!=hash(&bytes) { return Ok(()); }
    for (id,public) in eligible {
        if let Some(signature) = data.signatures.get(&id).filter(|sig|verify(&public,&bytes,sig).is_ok()) {
            key["signatures"][app.user_id(signer)][&id] = signature.clone();
        }
    }
    Ok(())
}

pub(super) async fn add_device(app: &App,owner: &str,id: &str,key: &mut Value,identity: &cross_signing::Identity) -> Result<()> {
    let keys = cross_public(identity.self_signing_key.as_ref()).ok().into_iter().collect();
    overlay(app,owner,&device_slot(id),key,keys).await
}

pub(super) async fn add_master(app: &App,viewer: &str,owner: &str,key: &mut Value,devices: &Map<String,Value>) -> Result<()> {
    let mut public_devices = Vec::new();
    for (id,device) in devices {
        let signing_id = format!("ed25519:{id}");
        if let Ok(key) = public(&device["keys"][&signing_id]) { public_devices.push((signing_id,key)); }
    }
    overlay(app,owner,&master_slot(owner),key,public_devices).await?;
    if viewer!=owner {
        let identity = cross_signing::read(app,viewer).await?.map(|(_,id)|id).unwrap_or_default();
        let keys = cross_public(identity.user_signing_key.as_ref()).ok().into_iter().collect();
        overlay(app,viewer,&master_slot(owner),key,keys).await?;
    }
    Ok(())
}
