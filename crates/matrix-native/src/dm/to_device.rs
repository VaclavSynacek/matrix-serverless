use super::*;

// Up to three DynamoDB actions per delivery, plus sender and transaction
// checks, must fit the 100-action transaction limit.
const MAX_DELIVERIES: usize = 32;
const MAX_TRANSACTION_PAYLOAD: usize = 3 * 1024 * 1024;

fn partition(user: &str, device: &str) -> String { format!("inbox#{user}#{device}") }

async fn head_for(app: &App, pk: &str) -> Result<u64> {
    app.read(pk,"head").await?.map_or(Ok(0), |row| integer(&row,"seq").ok_or_else(unavailable))
}

pub(super) async fn head(app: &App, session: &Session) -> Result<u64> {
    head_for(app,&partition(&session.user,&session.device)).await
}

pub(super) async fn batch(app: &App, session: &Session, since: u64, head: u64) -> Result<(u64,Vec<Value>)> {
    batch_with_limit(app,session,since,head,32).await
}

pub(super) async fn batch_with_limit(app: &App, session: &Session, since: u64, head: u64, limit: u64) -> Result<(u64,Vec<Value>)> {
    if since > head { return Err(invalid()); }
    if since == head || limit==0 { return Ok((since,vec![])); }
    let pk = partition(&session.user,&session.device);
    let page = app.db().await.query().table_name(&app.table).consistent_read(true)
        .key_condition_expression("pk = :pk AND sk BETWEEN :lo AND :hi")
        .expression_attribute_values(":pk",string(pk))
        .expression_attribute_values(":lo",string(event_key(since+1)))
        .expression_attribute_values(":hi",string(event_key(head)))
        .limit(limit.min(32) as i32).send().await.map_err(|_| unavailable())?;
    let mut events = Vec::new();
    let mut last = since;
    for row in page.items() {
        last += 1;
        if text(row,"sk") != Some(event_key(last).as_str()) { return Err(unavailable()); }
        events.push(serde_json::from_str(text(row,"json").ok_or_else(unavailable)?).map_err(|_| unavailable())?);
    }
    if events.is_empty() { return Err(unavailable()); }
    Ok((last,events))
}

fn allowed_kind(kind: &str) -> bool {
    matches!(kind,"m.room.encrypted" | "m.room_key_request" | "m.room_key.withheld"
        | "m.key.verification.request" | "m.key.verification.ready" | "m.key.verification.start"
        | "m.key.verification.accept" | "m.key.verification.key" | "m.key.verification.mac"
        | "m.key.verification.done" | "m.key.verification.cancel")
}

async fn recipients(app: &App,user: &str, explicit: HashMap<String,Value>) -> Result<Vec<(String,Value)>> {
    let pk = format!("device-keys#{user}");
    for (device,content) in &explicit {
        if !content.is_object() || (device!="*" && (device.is_empty() || device.len()>64
            || !device.bytes().all(|b|b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))) { return Err(invalid()); }
    }
    if let Some(wildcard) = explicit.get("*") {
        let mut result = Vec::new();
        let mut cursor = None;
        loop {
            let page = app.db().await.query().table_name(&app.table).consistent_read(true)
                .key_condition_expression("pk = :pk").expression_attribute_values(":pk",string(&pk))
                .limit((MAX_DELIVERIES+1) as i32).set_exclusive_start_key(cursor).send().await.map_err(|_|unavailable())?;
            for row in page.items() {
                let device = text(row,"sk").ok_or_else(unavailable)?;
                if app.device_revoked(user,device).await? { continue; }
                result.push((device.to_owned(),explicit.get(device).unwrap_or(wildcard).clone()));
                if result.len()>MAX_DELIVERIES { return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many active recipients")); }
            }
            cursor = page.last_evaluated_key.filter(|key|!key.is_empty());
            if cursor.is_none() { return Ok(result); }
        }
    }
    let mut result = Vec::new();
    for (device,content) in explicit {
        if app.read(&pk,&device).await?.is_some() { result.push((device,content)); }
    }
    Ok(result)
}

#[derive(Deserialize)]
pub(super) struct SendToDevice { messages: HashMap<String,HashMap<String,Value>> }

pub(super) async fn send(State(app): State<Arc<App>>, headers: HeaderMap, Path((kind,txn)): Path<(String,String)>, Json(body): Json<SendToDevice>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    rooms::key_features(&app,&session.user)?;
    if !allowed_kind(&kind) || txn.is_empty() || txn.len()>128 { return Err(invalid()); }
    if body.messages.len() > 10 || body.messages.values().map(HashMap::len).sum::<usize>() > MAX_DELIVERIES { return Err(invalid()); }
    let txn_key = format!("{}#device#{}#{}",session.id,digest(&kind),digest(&txn));
    // Read the previous scope too so a deployment does not replay old requests.
    let legacy_key = format!("{}#device#{}",session.id,digest(&txn));
    if app.read("txn",&txn_key).await?.is_some() || app.read("txn",&legacy_key).await?.is_some() { return Ok(Json(json!({}))); }
    let peers = rooms::key_peers(&app,&session.user).await?;
    let mut deliveries = Vec::new();
    let mut bytes = 0;
    for (user_id,devices) in body.messages {
        let id = ruma_common::UserId::parse(user_id.as_str()).map_err(|_|invalid())?;
        let user = rooms::account_localpart(&app,&id)?;
        if !peers.contains(user) { return Err(forbidden()); }
        for (device,content) in recipients(&app,user,devices).await? {
            if app.device_revoked(user,&device).await? { continue; }
            let event = json!({"sender":app.user_id(&session.user),"type":kind,"content":content}).to_string();
            bytes += event.len();
            if deliveries.len() >= MAX_DELIVERIES || bytes > MAX_TRANSACTION_PAYLOAD {
                return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","To-device delivery batch exceeds the transaction limit"));
            }
            deliveries.push((user.to_owned(),device,event));
        }
    }
    for attempt in 0..6 {
        if attempt>0 { app.auth(&headers).await?; }
        if app.read("txn",&txn_key).await?.is_some() { return Ok(Json(json!({}))); }
        let put = |row| -> Result<TransactWriteItem> {
            let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)").build().map_err(|_| unavailable())?;
            Ok(TransactWriteItem::builder().put(put).build())
        };
        let mut actions = vec![put(key("txn",&txn_key))?];
        let mut active = std::collections::BTreeSet::from([(&session.user,&session.device)]);
        for (user,device,event) in &deliveries {
            if app.device_revoked(user,device).await? { continue; }
            active.insert((user,device));
            let pk = partition(user,device);
            let head = head_for(&app,&pk).await?;
            let next = head.checked_add(1).ok_or_else(unavailable)?;
            let update = Update::builder().table_name(&app.table).set_key(Some(key(&pk,"head")))
                .update_expression("SET seq = :next").expression_attribute_values(":next",number(next));
            let update = if head == 0 { update.condition_expression("attribute_not_exists(pk)") } else {
                update.condition_expression("seq = :old").expression_attribute_values(":old",number(head))
            }.build().map_err(|_| unavailable())?;
            actions.push(TransactWriteItem::builder().update(update).build());
            let mut row = key(&pk,&event_key(next));
            row.insert("json".into(),string(event));
            actions.push(put(row)?);
        }
        // A revocation racing a share forces the inbox write to retry. The
        // next attempt drops that device without starving active recipients.
        for (user,device) in active {
            let check = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table)
                .set_key(Some(key(&format!("devices#{user}"),device)))
                .condition_expression("attribute_not_exists(revoked_at)").build().map_err(|_|unavailable())?;
            actions.push(TransactWriteItem::builder().condition_check(check).build());
        }
        if app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.is_ok() { return Ok(Json(json!({}))); }
        tokio::time::sleep(Duration::from_millis(20 * (attempt+1))).await;
    }
    if app.read("txn",&txn_key).await?.is_some() { return Ok(Json(json!({}))); }
    Err(unavailable())
}
