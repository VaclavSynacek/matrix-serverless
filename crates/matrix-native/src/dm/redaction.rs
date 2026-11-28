//! Local redaction of encrypted messages and reactions in version-6 private rooms.
use super::*;
use ruma_common::{EventId,RoomId};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input { reason: Option<String> }

pub(super) async fn redact(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,target,txn)): Path<(String,String,String)>,Json(body): Json<Input>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    if !experimental { return Err(forbidden()); }
    let room = RoomId::parse(room).map_err(|_|invalid())?;
    EventId::parse(target.as_str()).map_err(|_|invalid())?;
    if txn.is_empty() || txn.len()>128 || body.reason.as_ref().is_some_and(|reason|reason.len()>512) { return Err(invalid()); }
    let txn_key = format!("{}#redact#{}#{}",session.id,digest(room.as_str()),digest(&txn));
    let sender = app.user_id(&session.user);
    let id = format!("${}",random()?);
    for attempt in 0..6 {
        if let Some(row) = app.read("txn",&txn_key).await? {
            return Ok(Json(json!({"event_id":text(&row,"event_id").ok_or_else(unavailable)?})));
        }
        let (seq,original) = indexed_event(&app,&session,&partition,&target).await?;
        if !matches!(original["type"].as_str(),Some("m.room.encrypted" | "m.reaction")) || original.get("state_key").is_some() { return Err(invalid()); }
        let permission = rooms::can_redact(&app,&partition,&session.user,original["sender"]==sender).await?;
        let event = json!({"type":"m.room.redaction","event_id":id,"sender":sender,"redacts":target,
            "content":body.reason.as_ref().map_or_else(||json!({}),|reason|json!({"reason":reason})),"origin_server_ts":now_ms()});
        let mut actions = vec![permission,rooms::membership_check(&app,&room,&session.user)?,app.active_device_check(&session.user,&session.device)?];
        let mut entry = key("txn",&txn_key);
        entry.insert("event_id".into(),string(&id));
        let put = Put::builder().table_name(&app.table).set_item(Some(entry)).condition_expression("attribute_not_exists(pk)")
            .build().map_err(|_|unavailable())?;
        actions.push(TransactWriteItem::builder().put(put).build());
        // Preserve the first redaction reason. Never rewrite a state event or
        // delete the target's position, so cursors and receipts stay valid.
        if original["unsigned"].get("redacted_because").is_none() {
            let target_key = event_key(seq);
            let row = app.read(&partition,&target_key).await?.ok_or_else(unavailable)?;
            let before = text(&row,"json").ok_or_else(unavailable)?;
            let mut after: Value = serde_json::from_str(before).map_err(|_|unavailable())?;
            if after["unsigned"].get("redacted_because").is_some() { continue; }
            if after["type"]=="m.reaction" {
                if let Some(release) = reactions::release(&app,&partition,&after).await? { actions.push(release); }
            }
            after["content"] = json!({});
            after["unsigned"]["redacted_because"] = event.clone();
            let update = Update::builder().table_name(&app.table).set_key(Some(key(&partition,&target_key)))
                .condition_expression("#json = :before").update_expression("SET #json = :after")
                .expression_attribute_names("#json","json").expression_attribute_values(":before",string(before))
                .expression_attribute_values(":after",string(after.to_string())).build().map_err(|_|unavailable())?;
            actions.push(TransactWriteItem::builder().update(update).build());
        }
        rooms::append_events(&app,&room,vec![event],&mut actions).await?;
        if app.db().await.transact_write_items().set_transact_items(Some(actions)).send().await.is_ok() {
            return Ok(Json(json!({"event_id":id})));
        }
        app.auth(&headers).await?;
        rooms::authorized_partition(&app,&session,room.as_str()).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    if let Some(row) = app.read("txn",&txn_key).await? {
        return Ok(Json(json!({"event_id":text(&row,"event_id").ok_or_else(unavailable)?})));
    }
    Err(unavailable())
}
