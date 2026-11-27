//! Clear Matrix relation metadata for local encrypted messages.
use super::*;
use aws_sdk_dynamodb::types::ConditionCheck;

pub(super) fn canonical_relation(kind: &str) -> &str {
    if kind=="io.element.thread" { "m.thread" } else { kind }
}

pub(super) fn relation_type(content: &Value) -> Option<&str> {
    content["m.relates_to"]["rel_type"].as_str().map(canonical_relation)
}

// Retain the original key prefix so existing indexed annotations remain visible.
fn relation_key(target: &str,seq: u64) -> String { format!("annotation#{}#{seq:020}",digest(target)) }

pub(super) fn index(app: &App,partition: &str,content: &Value,seq: u64) -> Result<TransactWriteItem> {
    let target = content["m.relates_to"]["event_id"].as_str().ok_or_else(invalid)?;
    let mut row = key(partition,&relation_key(target,seq));
    row.insert("seq".into(),number(seq));
    row.insert("relation_type".into(),string(relation_type(content).ok_or_else(invalid)?));
    let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

pub(super) async fn bundles(app: &App,session: &Session,partition: &str,event: &Value,upper: u64) -> Result<(Option<Value>,Option<Value>)> {
    if event["type"]!="m.room.encrypted" { return Ok((None,None)); }
    let target = event["event_id"].as_str().ok_or_else(unavailable)?;
    let Some(marker) = app.read(partition,&format!("id#{target}")).await? else { return Ok((None,None)); };
    let has = |key|marker.get(key).and_then(|value|value.as_bool().ok())==Some(&true);
    let thread = async { if has("is_thread_root") {thread_bundle(app,session,partition,event,target,upper).await} else {Ok(None)} };
    let replacement = async {
        if has("has_replacements") && event["unsigned"].get("redacted_because").is_none() {
            replacement_bundle(app,session,partition,event,target,upper).await
        } else { Ok(None) }
    };
    tokio::try_join!(thread,replacement)
}

async fn replacement_bundle(app: &App,session: &Session,partition: &str,event: &Value,target: &str,upper: u64) -> Result<Option<Value>> {
    let data = account_data::snapshot(app,&session.user).await?;
    if !data.allows_timeline_event(event) { return Ok(None); }
    let rows = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(false).limit(32)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(partition))
        .expression_attribute_values(":first",string(relation_key(target,0)))
        .expression_attribute_values(":last",string(relation_key(target,upper))).send().await.map_err(|_|unavailable())?;
    for row in rows.items() {
        if text(row,"relation_type").is_some_and(|kind|kind!="m.replace") { continue; }
        let seq = integer(row,"seq").ok_or_else(unavailable)?;
        let row = app.read(partition,&event_key(seq)).await?.ok_or_else(unavailable)?;
        let replacement = event_response(&row,session)?;
        if replacement["type"]=="m.room.encrypted" && replacement["sender"]==event["sender"]
            && relation_type(&replacement["content"])==Some("m.replace") && replacement["content"]["m.relates_to"]["event_id"]==target {
            // The original is unchanged; only the client can decrypt and apply the edit.
            return Ok(Some(replacement));
        }
    }
    Ok(None)
}

async fn thread_bundle(app: &App,session: &Session,partition: &str,event: &Value,target: &str,upper: u64) -> Result<Option<Value>> {
    let rows = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(false).limit(49)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(partition))
        .expression_attribute_values(":first",string(relation_key(target,0)))
        .expression_attribute_values(":last",string(relation_key(target,upper))).send().await.map_err(|_|unavailable())?;
    // Don't report an approximate count. Large threads still use /relations.
    if rows.items().len()>48 || rows.last_evaluated_key().is_some_and(|key|!key.is_empty()) { return Ok(None); }
    let data = account_data::snapshot(app,&session.user).await?;
    let own = app.user_id(&session.user);
    let mut participated = event["sender"]==own;
    let mut latest = None;
    let mut count = 0;
    for row in rows.items() {
        if text(row,"relation_type").is_some_and(|kind|kind!="m.thread") { continue; }
        let seq = integer(row,"seq").ok_or_else(unavailable)?;
        let row = app.read(partition,&event_key(seq)).await?.ok_or_else(unavailable)?;
        let reply = event_response(&row,session)?;
        let meta = &reply["content"]["m.relates_to"];
        if reply["type"]!="m.room.encrypted" || relation_type(&reply["content"])!=Some("m.thread") || meta["event_id"]!=target
            || !data.allows_timeline_event(&reply) { continue; }
        participated |= reply["sender"]==own;
        count += 1;
        if latest.is_none() { latest = Some(reply); }
    }
    let Some(mut latest) = latest else { return Ok(None); };
    // A thread preview should show an edited latest reply, without recursively
    // building thread bundles for that child.
    let latest_id = latest["event_id"].as_str().ok_or_else(unavailable)?;
    let marker = app.read(partition,&format!("id#{latest_id}")).await?;
    if marker.as_ref().and_then(|row|row.get("has_replacements")).and_then(|value|value.as_bool().ok())==Some(&true) {
        if let Some(replacement) = replacement_bundle(app,session,partition,&latest,latest_id,upper).await? {
            latest["unsigned"]["m.relations"]["m.replace"] = replacement;
        }
    }
    Ok(Some(json!({"count":count,"latest_event":latest,"current_user_participated":participated})))
}

fn thread_activity_key(seq: u64) -> String { format!("thread-activity#{seq:020}") }

pub(super) fn thread_activity(app: &App,partition: &str,content: &Value,seq: u64,id: &str) -> Result<TransactWriteItem> {
    let root = content["m.relates_to"]["event_id"].as_str().ok_or_else(invalid)?;
    let mut row = key(partition,&thread_activity_key(seq));
    row.insert("root".into(),string(root));
    row.insert("event_id".into(),string(id));
    row.insert("seq".into(),number(seq));
    let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

#[derive(Deserialize)]
pub(super) struct ThreadPage { from: Option<String>, limit: Option<usize>, include: Option<String> }

pub(super) async fn threads(State(app): State<Arc<App>>,headers: HeaderMap,Path(room): Path<String>,Query(query): Query<ThreadPage>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let include = query.include.as_deref().unwrap_or("all");
    if !matches!(include,"all" | "participated") || query.limit==Some(0) { return Err(invalid()); }
    if !experimental { return Ok(Json(json!({"chunk":[]}))); }
    let scope = format!("threads:{}:{include}",digest(&room));
    let head = app.head(&partition).await?;
    let (snapshot,from) = if let Some(token) = query.from.as_deref() {
        let (snapshot,position) = token.split_once('~').ok_or_else(invalid)?;
        let snapshot: u64 = snapshot.parse().map_err(|_|invalid())?;
        (snapshot,session.parse(&format!("{scope}:{snapshot}"),position)?)
    } else {(head,head)};
    if from>snapshot || snapshot>head { return Err(invalid()); }
    if from==0 { return Ok(Json(json!({"chunk":[]}))); }
    let limit = query.limit.unwrap_or(10).min(20);
    let rows = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(false).limit(32)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(&partition))
        .expression_attribute_values(":first",string(thread_activity_key(1)))
        .expression_attribute_values(":last",string(thread_activity_key(from))).send().await.map_err(|_|unavailable())?;
    let mut roots = std::collections::BTreeMap::<String,Value>::new();
    let mut chunk = Vec::new();
    let mut end = from;
    let mut more = rows.last_evaluated_key().is_some_and(|key|!key.is_empty());
    for row in rows.items() {
        if chunk.len()==limit { more = true; break; }
        end = integer(row,"seq").and_then(|seq|seq.checked_sub(1)).ok_or_else(unavailable)?;
        let root = text(row,"root").ok_or_else(unavailable)?;
        if !roots.contains_key(root) {
            let (_,mut event) = indexed_event(&app,&session,&partition,root).await?;
            add_relation_bundles(&app,&session,&partition,Some(&room),snapshot,&mut event).await?;
            event["room_id"] = json!(&room);
            roots.insert(root.into(),event);
        }
        let event = roots.get(root).ok_or_else(unavailable)?;
        let thread = &event["unsigned"]["m.relations"]["m.thread"];
        let activity = text(row,"event_id").ok_or_else(unavailable)?;
        // Older activity rows for the same root are skipped. Only the latest
        // visible reply represents the thread, even after a reply is redacted.
        if thread["latest_event"]["event_id"]==activity && (include=="all" || thread["current_user_participated"]==true) {
            chunk.push(event.clone());
        }
    }
    app.auth(&headers).await?;
    rooms::authorized_partition(&app,&session,&room).await?;
    let mut response = json!({"chunk":chunk});
    if more && end>0 && end<from { response["next_batch"] = json!(format!("{snapshot}~{}",session.cursor(&format!("{scope}:{snapshot}"),end))); }
    Ok(Json(response))
}

fn slot_key(event: &Value) -> Result<String> {
    let relation = &event["content"]["m.relates_to"];
    let identity = [event["sender"].as_str().ok_or_else(unavailable)?, relation["event_id"].as_str().ok_or_else(unavailable)?,
        relation["key"].as_str().ok_or_else(unavailable)?];
    Ok(format!("annotation-slot#{}",digest(&serde_json::to_string(&identity).map_err(|_|unavailable())?)))
}

pub(super) async fn reserve(app: &App,partition: &str,event: &Value) -> Result<TransactWriteItem> {
    let sk = slot_key(event)?;
    if app.read(partition,&sk).await?.as_ref().and_then(|row|text(row,"reaction_id")).is_some() {
        return Err(Error(StatusCode::BAD_REQUEST,"M_DUPLICATE_ANNOTATION","This reaction already exists"));
    }
    let write = Update::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
        .condition_expression("attribute_not_exists(reaction_id)").update_expression("SET reaction_id = :event")
        .expression_attribute_values(":event",string(event["event_id"].as_str().ok_or_else(unavailable)?)).build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().update(write).build())
}

pub(super) async fn release(app: &App,partition: &str,event: &Value) -> Result<Option<TransactWriteItem>> {
    let sk = slot_key(event)?;
    let id = event["event_id"].as_str().ok_or_else(unavailable)?;
    let row = app.read(partition,&sk).await?;
    if row.as_ref().and_then(|row|text(row,"reaction_id"))!=Some(id) { return Ok(None); }
    let write = Update::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
        .condition_expression("reaction_id = :event").update_expression("REMOVE reaction_id")
        .expression_attribute_values(":event",string(id)).build().map_err(|_|unavailable())?;
    Ok(Some(TransactWriteItem::builder().update(write).build()))
}

#[derive(Deserialize)]
pub(super) struct Page { dir: Option<String>, from: Option<String>, to: Option<String>, limit: Option<u64> }

pub(super) async fn list(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,event)): Path<(String,String)>,Query(page): Query<Page>) -> Result<Json<Value>> {
    related(&app,&headers,&room,&event,None,None,page).await
}

pub(super) async fn list_relation(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,event,relation)): Path<(String,String,String)>,Query(page): Query<Page>) -> Result<Json<Value>> {
    related(&app,&headers,&room,&event,Some(&relation),None,page).await
}

pub(super) async fn list_type(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,event,relation,kind)): Path<(String,String,String,String)>,Query(page): Query<Page>) -> Result<Json<Value>> {
    related(&app,&headers,&room,&event,Some(&relation),Some(&kind),page).await
}

async fn related(app: &App,headers: &HeaderMap,room: &str,target: &str,relation: Option<&str>,kind: Option<&str>,page: Page) -> Result<Json<Value>> {
    let session = app.auth(headers).await?;
    let (partition,experimental) = rooms::authorized_partition(app,&session,room).await?;
    let (_,parent) = indexed_event(app,&session,&partition,target).await?;
    let backwards = match page.dir.as_deref().unwrap_or("b") {"b"=>true,"f"=>false,_=>return Err(invalid())};
    if !experimental { return Ok(Json(json!({"chunk":[]}))); }
    let relation = relation.map(canonical_relation);
    let redacted_at_start = parent["unsigned"].get("redacted_because").is_some();
    if redacted_at_start && relation.is_some_and(|kind|kind!="m.thread") { return Ok(Json(json!({"chunk":[]}))); }
    let scope = format!("relations:{}:{}:{}",digest(room),digest(target),if backwards {"b"} else {"f"});
    let position = |token: &str|session.parse(&scope,token).or_else(|_|history_boundary(app,&session,room,experimental,token));
    let head = app.head(&partition).await?;
    let from = page.from.as_deref().map(position).transpose()?.unwrap_or(if backwards {head} else {0});
    let to = page.to.as_deref().map(position).transpose()?.unwrap_or(if backwards {0} else {head});
    if from>head || to>head { return Err(invalid()); }
    let (lower,upper) = if backwards {(to,from)} else {(from,to)};
    let limit = page.limit.unwrap_or(10).min(32);
    if lower>=upper || limit==0 { return Ok(Json(json!({"chunk":[]}))); }
    // Limit the number of index rows examined, even if all were redacted.
    let rows = app.db().await.query().table_name(&app.table).consistent_read(true).scan_index_forward(!backwards).limit(limit as i32)
        .key_condition_expression("pk = :pk AND sk BETWEEN :first AND :last")
        .expression_attribute_values(":pk",string(&partition))
        .expression_attribute_values(":first",string(relation_key(target,lower+1)))
        .expression_attribute_values(":last",string(relation_key(target,upper))).send().await.map_err(|_|unavailable())?;
    let mut chunk = Vec::new();
    let mut end = from;
    let data = account_data::snapshot(app,&session.user).await?;
    for row in rows.items() {
        let seq = integer(row,"seq").ok_or_else(unavailable)?;
        end = if backwards {seq-1} else {seq};
        if text(row,"relation_type").is_some_and(|indexed|relation.is_some_and(|wanted|canonical_relation(indexed)!=wanted)) { continue; }
        let event = app.read(&partition,&event_key(seq)).await?.ok_or_else(unavailable)?;
        let mut event = event_response(&event,&session)?;
        let meta = &event["content"]["m.relates_to"];
        let event_relation = relation_type(&event["content"]);
        let supported = matches!((event["type"].as_str(),event_relation),
            (Some("m.reaction"),Some("m.annotation")) | (Some("m.room.encrypted"),Some("m.replace" | "m.thread")));
        if supported && (!redacted_at_start || event_relation==Some("m.thread"))
            && meta["event_id"]==target && relation.is_none_or(|value|event_relation==Some(value))
            && kind.is_none_or(|value|event["type"]==value) && data.allows_timeline_event(&event) {
            event["room_id"] = json!(room);
            chunk.push(event);
        }
    }
    bundle_page(app,&session,&partition,Some(room),head,&mut chunk).await?;
    app.auth(headers).await?;
    rooms::authorized_partition(app,&session,room).await?;
    let (_,parent) = indexed_event(app,&session,&partition,target).await?;
    if parent["unsigned"].get("redacted_because").is_some() {
        // Redacting the root does not redact independently sent replies.
        // However, reactions and replacements should no longer be served.
        chunk.retain(|event|relation_type(&event["content"])==Some("m.thread"));
    }
    let mut response = json!({"chunk":chunk});
    if rows.last_evaluated_key().is_some_and(|key|!key.is_empty()) && end!=from && (backwards && end>to || !backwards && end<to) {
        response["next_batch"] = json!(session.cursor(&scope,end));
    }
    Ok(Json(response))
}

pub(super) async fn authorize(app: &App,session: &Session,partition: &str,content: &Value) -> Result<(TransactWriteItem,Option<String>)> {
    if content.as_object().is_none_or(|fields|fields.len()!=1) { return Err(invalid()); }
    let relation = content["m.relates_to"].as_object().filter(|fields|fields.len()==3).ok_or_else(invalid)?;
    if relation.get("rel_type").and_then(Value::as_str)!=Some("m.annotation") { return Err(invalid()); }
    let annotation = relation.get("key").and_then(Value::as_str).ok_or_else(invalid)?;
    if annotation.is_empty() || annotation.len()>128 || annotation.chars().any(char::is_control) { return Err(invalid()); }
    let id = relation.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
    target_check(app,session,partition,id,"m.annotation").await
}

pub(super) async fn authorize_edit(app: &App,session: &Session,partition: &str,content: &Value) -> Result<([TransactWriteItem;2],Option<String>)> {
    let relation = content["m.relates_to"].as_object().filter(|relation|relation.len()==2).ok_or_else(invalid)?;
    let id = relation.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
    let (check,thread) = target_check(app,session,partition,id,"m.replace").await?;
    let marker = Update::builder().table_name(&app.table).set_key(Some(key(partition,&format!("id#{id}"))))
        .condition_expression("attribute_exists(pk)").update_expression("SET has_replacements = :yes")
        .expression_attribute_values(":yes",Av::Bool(true)).build().map_err(|_|unavailable())?;
    Ok(([check,TransactWriteItem::builder().update(marker).build()],thread))
}

pub(super) async fn authorize_thread(app: &App,session: &Session,partition: &str,content: &Value) -> Result<[TransactWriteItem;2]> {
    let relation = content["m.relates_to"].as_object().ok_or_else(invalid)?;
    if relation.keys().any(|key|!matches!(key.as_str(),"rel_type" | "event_id" | "is_falling_back" | "m.in_reply_to"))
        || relation.get("is_falling_back").is_some_and(|value|!value.is_boolean()) { return Err(invalid()); }
    let root = relation.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
    if let Some(reply) = relation.get("m.in_reply_to") {
        let reply = reply.as_object().filter(|fields|fields.len()==1).ok_or_else(invalid)?;
        let id = reply.get("event_id").and_then(Value::as_str).ok_or_else(invalid)?;
        if id!=root {
            let (_,target) = indexed_event(app,session,partition,id).await?;
            let meta = &target["content"]["m.relates_to"];
            if target["type"]!="m.room.encrypted" { return Err(invalid()); }
            if target["unsigned"].get("redacted_because").is_some() {
                // Older client timelines may keep a redacted reply as their
                // fallback anchor. Verify the original thread in the durable
                // event index without putting removed metadata back on the wire.
                if relation.get("is_falling_back")!=Some(&Value::Bool(true)) { return Err(invalid()); }
                let row = app.read(partition,&format!("id#{id}")).await?.ok_or_else(unavailable)?;
                if text(&row,"thread_root")!=Some(root) { return Err(invalid()); }
            } else if !(relation_type(&target["content"])==Some("m.thread") && meta["event_id"]==root) { return Err(invalid()); }
        }
    }
    let (target,_) = target_check(app,session,partition,root,"m.thread").await?;
    // Record that this is an established thread in the same transaction as
    // the reply, so deleting the root cannot accidentally open a new thread.
    let root_marker = Update::builder().table_name(&app.table).set_key(Some(key(partition,&format!("id#{root}"))))
        .condition_expression("attribute_exists(pk)").update_expression("SET is_thread_root = :yes")
        .expression_attribute_values(":yes",Av::Bool(true)).build().map_err(|_|unavailable())?;
    Ok([target,TransactWriteItem::builder().update(root_marker).build()])
}

async fn target_check(app: &App,session: &Session,partition: &str,id: &str,relation: &str) -> Result<(TransactWriteItem,Option<String>)> {
    let (seq,event) = indexed_event(app,session,partition,id).await?;
    if event["type"]!="m.room.encrypted" { return Err(invalid()); }
    let redacted = event["unsigned"].get("redacted_because").is_some();
    if redacted {
        if relation!="m.thread" { return Err(invalid()); }
        let index = app.read(partition,&format!("id#{id}")).await?.ok_or_else(unavailable)?;
        if index.get("is_thread_root").and_then(|value|value.as_bool().ok())!=Some(&true) { return Err(invalid()); }
    }
    let existing = relation_type(&event["content"]);
    if relation=="m.replace" && event["sender"]!=app.user_id(&session.user) { return Err(forbidden()); }
    if (relation=="m.replace" && existing==Some("m.replace"))
        || (relation=="m.thread" && matches!(existing,Some("m.replace" | "m.thread"))) { return Err(invalid()); }
    let sk = event_key(seq);
    let row = app.read(partition,&sk).await?.ok_or_else(unavailable)?;
    let raw = text(&row,"json").ok_or_else(unavailable)?;
    let target: Value = serde_json::from_str(raw).map_err(|_|unavailable())?;
    if target["unsigned"].get("redacted_because").is_some()!=redacted { return Err(invalid()); }
    // Preserve the target state observed during authorization through commit.
    let check = ConditionCheck::builder().table_name(&app.table).set_key(Some(key(partition,&sk)))
        .condition_expression("#json = :current").expression_attribute_names("#json","json")
        .expression_attribute_values(":current",string(raw)).build().map_err(|_|unavailable())?;
    let meta = &target["content"]["m.relates_to"];
    let thread = if relation_type(&target["content"])==Some("m.thread") { meta["event_id"].as_str().map(str::to_owned) }
        else if meta["rel_type"]=="m.replace" && relation=="m.annotation" {
            // An annotation of a replacement inherits the edited event's thread.
            app.read(partition,&format!("id#{id}")).await?.as_ref().and_then(|index|text(index,"thread_root")).map(str::to_owned)
        } else { None };
    Ok((TransactWriteItem::builder().condition_check(check).build(),thread))
}
