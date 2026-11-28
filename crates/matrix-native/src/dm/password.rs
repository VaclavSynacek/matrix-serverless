use super::*;
use argon2::{PasswordHasher, password_hash::SaltString};
use aws_sdk_dynamodb::types::ConditionCheck;

#[derive(Deserialize)]
pub(super) struct Change {
    new_password: String,
    #[serde(default = "yes")]
    logout_devices: bool,
    auth: Option<PasswordStage>,
}
fn yes() -> bool { true }

#[derive(Deserialize)]
pub(super) struct PasswordStage {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)] // Missing session still fails validation against the issued challenge.
    session: String,
    identifier: Identifier,
    password: String,
}

pub(super) fn challenge(session: &Session, scope: &str, errcode: Option<&str>) -> Response {
    let mut body = json!({
        "flows":[{"stages":["m.login.password"]}],
        "params":{}, "session":session.cursor(scope,now_ms()/1000 + 300)
    });
    if let Some(code) = errcode {
        body["errcode"] = json!(code);
        body["error"] = json!("Password authentication failed or expired");
    }
    (StatusCode::UNAUTHORIZED,Json(body)).into_response()
}

pub(super) async fn verify_stage(app: &App, session: &Session, scope: &str, auth: PasswordStage, hash: String) -> Result<bool> {
    if auth.kind != "m.login.password" || auth.identifier.kind != "m.id.user" || auth.password.len() > 512
        || !(auth.identifier.user == session.user || auth.identifier.user == app.user_id(&session.user))
        || !session.parse(scope,&auth.session).is_ok_and(|expiry| expiry >= now_ms()/1000) { return Ok(false); }
    let permit = app.passwords.clone().try_acquire_owned().map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS,"M_LIMIT_EXCEEDED","Try again later"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|hash|Argon2::default().verify_password(auth.password.as_bytes(),&hash).is_ok())
    }).await.map_err(|_|unavailable())
}

pub(super) async fn change(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Change>) -> Result<Response> {
    if !app.managed_users {
        return Err(Error(StatusCode::NOT_IMPLEMENTED,"M_UNRECOGNIZED","Password changes require a managed account"));
    }
    let session = app.auth(&headers).await?;
    if !(12..=512).contains(&body.new_password.len()) {
        return Err(Error(StatusCode::BAD_REQUEST,"M_WEAK_PASSWORD","Use a password between 12 and 512 bytes"));
    }
    let credential = app.credential(&session.user).await?.ok_or_else(unknown_token)?;
    let field = |k| text(&credential,k).map(str::to_owned).ok_or_else(unavailable);
    let (activation,epoch,old_hash) = (field("activation")?,field("epoch")?,field("password_hash")?);
    if session.epoch.as_deref() != Some(&epoch) { return Err(unknown_token()); }
    // No UIA state or plaintext password is persisted. The HMAC binds the
    // challenge to this session, request parameters and current verifier.
    let scope = format!("password:{}:{}:{}",body.logout_devices,digest(&old_hash),digest(&body.new_password));
    let Some(auth) = body.auth else { return Ok(challenge(&session,&scope,None)); };
    if auth.kind != "m.login.password" || auth.identifier.kind != "m.id.user" || auth.password.len() > 512
        || !(auth.identifier.user == session.user || auth.identifier.user == app.user_id(&session.user))
        || !session.parse(&scope,&auth.session).is_ok_and(|expiry| expiry >= now_ms()/1000)
    { return Ok(challenge(&session,&scope,Some("M_FORBIDDEN"))); }
    let permit = app.passwords.clone().try_acquire_owned().map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS,"M_LIMIT_EXCEEDED","Try again later"))?;
    let verify_hash = old_hash.clone();
    let hashed = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let _permit = permit;
        let hash = PasswordHash::new(&verify_hash).map_err(|_| unavailable())?;
        if Argon2::default().verify_password(auth.password.as_bytes(),&hash).is_err() { return Ok(None); }
        let mut entropy = [0; 16];
        getrandom::fill(&mut entropy).map_err(|_| unavailable())?;
        let salt = SaltString::encode_b64(&entropy).map_err(|_| unavailable())?;
        Ok(Some(Argon2::default().hash_password(body.new_password.as_bytes(),&salt).map_err(|_| unavailable())?.to_string()))
    }).await.map_err(|_| unavailable())??;
    let Some(hashed) = hashed else { return Ok(challenge(&session,&scope,Some("M_FORBIDDEN"))); };
    let next_epoch = if body.logout_devices { random()? } else { epoch.clone() };
    let roster = ConditionCheck::builder().table_name(&app.table).set_key(Some(key("roster",&session.user)))
        .condition_expression("activation = :generation").expression_attribute_values(":generation",string(&activation))
        .build().map_err(|_| unavailable())?;
    let change = Update::builder().table_name(&app.table).set_key(Some(key("credential",&session.user)))
        .condition_expression("activation = :generation AND #epoch = :old AND password_hash = :verifier")
        .update_expression("SET #epoch = :next, password_hash = :hash")
        .expression_attribute_names("#epoch","epoch").expression_attribute_values(":generation",string(activation))
        .expression_attribute_values(":old",string(&epoch)).expression_attribute_values(":verifier",string(old_hash))
        .expression_attribute_values(":next",string(&next_epoch)).expression_attribute_values(":hash",string(hashed))
        .build().map_err(|_| unavailable())?;
    let mut actions = vec![TransactWriteItem::builder().condition_check(roster).build(),TransactWriteItem::builder().update(change).build()];
    if body.logout_devices {
        let keep_session = Update::builder().table_name(&app.table).set_key(Some(key("session",&session.id)))
            .condition_expression("#epoch = :old AND expires > :now").update_expression("SET #epoch = :next")
            .expression_attribute_names("#epoch","epoch").expression_attribute_values(":old",string(epoch))
            .expression_attribute_values(":next",string(next_epoch)).expression_attribute_values(":now",number(now_ms()/1000))
            .build().map_err(|_| unavailable())?;
        actions.push(TransactWriteItem::builder().update(keep_session).build());
    }
    app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.map_err(|_| unavailable())?;
    Ok(Json(json!({})).into_response())
}
