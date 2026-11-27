//! In-room Matrix key verification control events, distinct from plaintext chat.
use super::*;
use ruma_common::{OwnedUserId,RoomId,UserId};

const EXCHANGE_WINDOW_MS: u64 = 10 * 60 * 1000;
const CLAIM_TTL_BUFFER_SECS: u64 = 60;

fn deadline(timestamp: u64) -> u64 { timestamp.saturating_add(EXCHANGE_WINDOW_MS) }

fn methods(value: &Value) -> bool {
    value.as_array().is_some_and(|values|!values.is_empty() && values.len()<=8
        && values.iter().all(|entry|entry.as_str().is_some_and(|method|!method.is_empty() && method.len()<=64)))
}

fn kind_fields(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        "m.key.verification.ready" => Some(&["from_device","methods"]),
        "m.key.verification.start" => Some(&["from_device","method","key_agreement_protocols","hashes","message_authentication_codes","short_authentication_string","secret"]),
        "m.key.verification.accept" => Some(&["method","key_agreement_protocol","hash","message_authentication_code","short_authentication_string","commitment"]),
        "m.key.verification.key" => Some(&["key"]),
        "m.key.verification.mac" => Some(&["keys","mac"]),
        "m.key.verification.done" => Some(&[]),
        "m.key.verification.cancel" => Some(&["code","reason"]),
        _ => None,
    }
}

fn valid_start(content: &Value) -> bool {
    match content["method"].as_str() {
        Some("m.sas.v1") => content.get("secret").is_none(),
        Some("m.reciprocate.v1") => content.as_object().is_some_and(|fields|fields.len()==4)
            && content["secret"].as_str().and_then(|secret|base64::engine::general_purpose::STANDARD_NO_PAD.decode(secret).ok())
                .is_some_and(|bytes|(8..=64).contains(&bytes.len())),
        _ => false,
    }
}

pub(super) fn is_control(kind: &str,content: &Value) -> bool {
    (kind=="m.room.message" && content["msgtype"]=="m.key.verification.request") || kind_fields(kind).is_some()
}

pub(super) async fn authorize(app: &App,session: &Session,room: &RoomId,partition: &str,kind: &str,content: &Value) -> Result<Vec<TransactWriteItem>> {
    let fields = content.as_object().ok_or_else(invalid)?;
    let own = app.user_id(&session.user);
    let mut actions = Vec::new();
    let peer: OwnedUserId = if kind=="m.room.message" {
        if !fields.keys().all(|key|matches!(key.as_str(),"msgtype" | "body" | "from_device" | "methods" | "to"))
            || content["from_device"]!=session.device || !methods(&content["methods"])
            || fields.get("body").is_some_and(|value|!value.as_str().is_some_and(|body|body.len()<=512)) { return Err(invalid()); }
        UserId::parse(content["to"].as_str().ok_or_else(invalid)?).map_err(|_|invalid())?
    } else {
        let allowed = kind_fields(kind).ok_or_else(invalid)?;
        if !fields.keys().all(|key|key=="m.relates_to" || allowed.contains(&key.as_str()))
            || fields.get("from_device").is_some_and(|device|device!=&session.device)
            || kind=="m.key.verification.ready" && (content["from_device"]!=session.device || !methods(&content["methods"]))
            || kind=="m.key.verification.start" && (content["from_device"]!=session.device || !valid_start(content)) { return Err(invalid()); }
        let relation = content["m.relates_to"].as_object().filter(|rel|rel.len()==2).ok_or_else(invalid)?;
        if relation.get("rel_type").and_then(Value::as_str)!=Some("m.reference") { return Err(invalid()); }
        let id = relation.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
        let (_,request) = indexed_event(app,session,partition,id).await?;
        if request["type"]!="m.room.message" || request["content"]["msgtype"]!="m.key.verification.request" { return Err(invalid()); }
        let expires = deadline(request["origin_server_ts"].as_u64().ok_or_else(unavailable)?);
        if now_ms()>=expires { return Err(forbidden()); }
        let sender = request["sender"].as_str().ok_or_else(unavailable)?;
        let recipient = request["content"]["to"].as_str().ok_or_else(unavailable)?;
        if sender!=own && recipient!=own { return Err(forbidden()); }
        let sk = format!("verification#{id}");
        let claim = app.read(partition,&sk).await?;
        if claim.as_ref().is_some_and(|row|["declined","cancelled"].iter().any(|field|row.contains_key(*field))
            || (row.contains_key("initiator_done") && row.contains_key("responder_done"))) {
            return Err(forbidden());
        }
        let responder = claim.as_ref().and_then(|row|text(row,"device"));
        let cancel = kind=="m.key.verification.cancel";
        let peer = if sender==own {
            // Other devices may observe an in-room request in sync, but they
            // cannot take over the initiating device's verification exchange.
            if request["content"]["from_device"]!=session.device || kind=="m.key.verification.ready" { return Err(forbidden()); }
            recipient
        } else {
            if responder.is_some_and(|device|device!=session.device) { return Err(forbidden()); }
            sender
        };
        if responder.is_none() {
            if !cancel && !(recipient==own && kind=="m.key.verification.ready") { return Err(forbidden()); }
            // A pre-acceptance decline and a ready compete for the same row.
            // Whichever commits first determines how later events are handled.
            let mut row = key(partition,&sk);
            if cancel { row.insert("declined".into(),Av::Bool(true)); }
            else { row.insert("device".into(),string(&session.device)); }
            row.insert("expires".into(),number(expires.div_ceil(1000)+CLAIM_TTL_BUFFER_SECS));
            let put = Put::builder().table_name(&app.table).set_item(Some(row))
                .condition_expression("attribute_not_exists(pk)").build().map_err(|_|unavailable())?;
            actions.push(TransactWriteItem::builder().put(put).build());
        } else if let Some(device) = responder {
            // Order every accepted event against cancellation and completion
            // using the same row. Neither side alone can close a completed exchange.
            let condition = "device = :device AND attribute_not_exists(cancelled) AND (attribute_not_exists(initiator_done) OR attribute_not_exists(responder_done))";
            let done_field = if sender==own {"initiator_done"} else {"responder_done"};
            let done = kind=="m.key.verification.done";
            if cancel || done {
                if done && claim.as_ref().is_some_and(|row|row.contains_key(done_field)) { return Err(forbidden()); }
                let field = if cancel {"cancelled"} else {done_field};
                let condition = format!("{condition} AND attribute_not_exists(#terminal)");
                let update = Update::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
                    .condition_expression(condition).update_expression("SET #terminal = :yes").expression_attribute_names("#terminal",field)
                    .expression_attribute_values(":device",string(device)).expression_attribute_values(":yes",Av::Bool(true))
                    .build().map_err(|_|unavailable())?;
                actions.push(TransactWriteItem::builder().update(update).build());
            } else {
                let check = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
                    .condition_expression(condition).expression_attribute_values(":device",string(device))
                    .build().map_err(|_|unavailable())?;
                actions.push(TransactWriteItem::builder().condition_check(check).build());
            }
        }
        UserId::parse(peer).map_err(|_|unavailable())?
    };
    if peer.as_str()==own { return Err(invalid()); }
    let user = rooms::account_localpart(app,&peer)?;
    if !rooms::joined_users(app,room).await?.iter().any(|joined|joined==user) { return Err(forbidden()); }
    actions.push(rooms::membership_check(app,room,user)?);
    Ok(actions)
}
