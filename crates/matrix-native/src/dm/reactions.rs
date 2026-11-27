//! Plaintext annotation metadata for local encrypted messages.
use super::*;
use aws_sdk_dynamodb::types::ConditionCheck;

pub(super) async fn authorize(app: &App,session: &Session,partition: &str,content: &Value) -> Result<TransactWriteItem> {
    if content.as_object().is_none_or(|fields|fields.len()!=1) { return Err(invalid()); }
    let relation = content["m.relates_to"].as_object().filter(|fields|fields.len()==3).ok_or_else(invalid)?;
    if relation.get("rel_type").and_then(Value::as_str)!=Some("m.annotation") { return Err(invalid()); }
    let annotation = relation.get("key").and_then(Value::as_str).ok_or_else(invalid)?;
    if annotation.is_empty() || annotation.len()>128 || annotation.chars().any(char::is_control) { return Err(invalid()); }
    let id = relation.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
    let (seq,event) = indexed_event(app,session,partition,id).await?;
    if event["type"]!="m.room.encrypted" || event["unsigned"].get("redacted_because").is_some() { return Err(invalid()); }
    let sk = event_key(seq);
    let row = app.read(partition,&sk).await?.ok_or_else(unavailable)?;
    let raw = text(&row,"json").ok_or_else(unavailable)?;
    let target: Value = serde_json::from_str(raw).map_err(|_|unavailable())?;
    if target["unsigned"].get("redacted_because").is_some() { return Err(invalid()); }
    // A reaction cannot commit after its target has been redacted.
    let check = ConditionCheck::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
        .condition_expression("#json = :current").expression_attribute_names("#json","json")
        .expression_attribute_values(":current",string(raw)).build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().condition_check(check).build())
}
