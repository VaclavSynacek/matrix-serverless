use super::*;
use serde::Serialize;

fn partition() -> &'static str { "cross-signing" }

#[derive(Default,Clone,Deserialize,Serialize,PartialEq)]
pub(super) struct Identity {
    pub master_key: Option<Value>,
    pub self_signing_key: Option<Value>,
    pub user_signing_key: Option<Value>,
}
#[derive(Deserialize)]
pub(super) struct Publish {
    #[serde(flatten)] keys: Identity,
    auth: Option<crate::dm::password::PasswordStage>,
}

pub(super) async fn read(app: &App,user: &str) -> Result<Option<(String,Identity)>> {
    app.read(partition(),user).await?.map(|row|{
        let raw = text(&row,"json").ok_or_else(unavailable)?;
        Ok((raw.to_owned(),serde_json::from_str(raw).map_err(|_|unavailable())?))
    }).transpose()
}

fn decode(value: &Value) -> Result<Vec<u8>> {
    STANDARD_NO_PAD.decode(value.as_str().ok_or_else(invalid)?).map_err(|_|invalid())
}
fn public_key(value: &Value,user: &str,usage: &str) -> Result<(String,VerifyingKey)> {
    if value["user_id"] != user || value["usage"] != json!([usage]) { return Err(invalid()); }
    let entries = value["keys"].as_object().filter(|entries|entries.len()==1).ok_or_else(invalid)?;
    let (id,encoded) = entries.iter().next().ok_or_else(invalid)?;
    if id.strip_prefix("ed25519:") != encoded.as_str() { return Err(invalid()); }
    let key = VerifyingKey::from_bytes(&decode(encoded)?.try_into().map_err(|_|invalid())?).map_err(|_|invalid())?;
    if key.is_weak() { return Err(invalid()); }
    Ok((id.clone(),key))
}

fn signed_object(value: &Value,user: &str,id: &str,key: &VerifyingKey) -> Result<Value> {
    let signature = value["signatures"][user][id].clone();
    let bytes = Signature::from_slice(&decode(&signature)?).map_err(|_|invalid())?;
    let mut payload = value.as_object().ok_or_else(invalid)?.clone();
    payload.remove("signatures");
    payload.remove("unsigned");
    key.verify_strict(&canonical_bytes(payload.clone())?,&bytes).map_err(|_|invalid())?;
    payload.insert("signatures".into(),json!({(user):{(id):signature}}));
    Ok(Value::Object(payload))
}

async fn prepare(app: &App,session: &Session, supplied: &Identity, prior: &Identity) -> Result<Identity> {
    let user = app.user_id(&session.user);
    let master = supplied.master_key.as_ref().or(prior.master_key.as_ref()).ok_or_else(invalid)?;
    let (master_id,master_public) = public_key(master,&user,"master")?;
    let master_key = if let Some(value) = &supplied.master_key {
        let device_id = format!("ed25519:{}",session.device);
        if value["signatures"][&user].get(&device_id).is_some() {
            let row = app.read(&format!("device-keys#{}",session.user),&session.device).await?.ok_or_else(invalid)?;
            let device: Value = serde_json::from_str(text(&row,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())?;
            let public = VerifyingKey::from_bytes(&decode(&device["keys"][&device_id])?.try_into().map_err(|_|invalid())?).map_err(|_|invalid())?;
            Some(signed_object(value,&user,&device_id,&public)?)
        } else {
            let mut value = value.as_object().ok_or_else(invalid)?.clone();
            value.remove("unsigned");
            value.remove("signatures");
            Some(Value::Object(value))
        }
    } else { prior.master_key.clone() };
    let same_master = prior.master_key.as_ref().is_some_and(|prior|prior["keys"]==master["keys"]);
    let validate = |value: &Option<Value>,previous: &Option<Value>,usage: &str| -> Result<Option<Value>> {
        match value {
            Some(value) => {
                let (id,_) = public_key(value,&user,usage)?;
                if id==master_id { return Err(invalid()); }
                Ok(Some(signed_object(value,&user,&master_id,&master_public)?))
            },
            None if same_master => Ok(previous.clone()),
            None => Ok(None),
        }
    };
    let self_signing_key = validate(&supplied.self_signing_key,&prior.self_signing_key,"self_signing")?;
    let user_signing_key = validate(&supplied.user_signing_key,&prior.user_signing_key,"user_signing")?;
    if self_signing_key.as_ref().zip(user_signing_key.as_ref()).is_some_and(|(a,b)|a["keys"]==b["keys"]) { return Err(invalid()); }
    Ok(Identity {master_key,self_signing_key,user_signing_key})
}

pub(super) async fn upload(State(app): State<Arc<App>>,headers: HeaderMap,Json(body): Json<Publish>) -> Result<Response> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    let (old,prior) = read(&app,&session.user).await?.map_or((None,Identity::default()),|(raw,identity)|(Some(raw),identity));
    let next = prepare(&app,&session,&body.keys,&prior).await?;
    if next==prior { return Ok(Json(json!({})).into_response()); }
    let raw = serde_json::to_string(&next).map_err(|_|unavailable())?;
    let mut actions = Vec::new();
    if prior.master_key.is_some() {
        let credential = app.credential(&session.user).await?.ok_or_else(unknown_token)?;
        if app.managed_users && text(&credential,"epoch")!=session.epoch.as_deref() { return Err(unknown_token()); }
        let hash = text(&credential,"password_hash").ok_or_else(unavailable)?.to_owned();
        let scope = format!("cross-signing:{}:{}:{}",digest(old.as_deref().unwrap_or_default()),digest(&raw),digest(&hash));
        let Some(auth) = body.auth else { return Ok(password::challenge(&session,&scope,None)); };
        if !password::verify_stage(&app,&session,&scope,auth,hash.clone()).await? {
            return Ok(password::challenge(&session,&scope,Some("M_FORBIDDEN")));
        }
        let check = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table)
            .set_key(Some(key(if app.managed_users {"credential"} else {"account"},&session.user)))
            .condition_expression(if app.managed_users {"password_hash = :hash AND #epoch = :epoch"} else {"password_hash = :hash"})
            .expression_attribute_values(":hash",string(hash));
        let check = if let Some(epoch) = session.epoch.as_ref().filter(|_|app.managed_users) {
            check.expression_attribute_names("#epoch","epoch").expression_attribute_values(":epoch",string(epoch))
        } else {check};
        actions.push(TransactWriteItem::builder().condition_check(check.build().map_err(|_|unavailable())?).build());
    }
    let verified = app.auth(&headers).await?;
    if verified.epoch!=session.epoch { return Err(unknown_token()); }
    let mut row = key(partition(),&session.user);
    row.insert("json".into(),string(&raw));
    let put = Put::builder().table_name(&app.table).set_item(Some(row));
    let put = match old {
        Some(old) => put.condition_expression("#data = :old").expression_attribute_names("#data","json").expression_attribute_values(":old",string(old)),
        None => put.condition_expression("attribute_not_exists(pk)"),
    }.build().map_err(|_|unavailable())?;
    let directory = Update::builder().table_name(&app.table).set_key(Some(key("device-directory","head")))
        .update_expression("ADD seq :one").expression_attribute_values(":one",number(1)).build().map_err(|_|unavailable())?;
    actions.push(TransactWriteItem::builder().put(put).build());
    actions.push(TransactWriteItem::builder().update(directory).build());
    let write = app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await;
    if write.is_err() && !read(&app,&session.user).await?.is_some_and(|(current,_)|current==raw) { return Err(unavailable()); }
    Ok(Json(json!({})).into_response())
}
