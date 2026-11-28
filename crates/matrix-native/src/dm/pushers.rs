//! Durable HTTP pusher registration. Registration never performs an outbound request.
use super::*;
use std::collections::BTreeMap;

const MAX_PUSHERS: usize = 16;

#[derive(Clone,Deserialize,serde::Serialize)]
struct Pusher {
    app_id: String,
    pushkey: String,
    app_display_name: String,
    device_display_name: String,
    lang: String,
    #[serde(skip_serializing_if="Option::is_none")]
    profile_tag: Option<String>,
    data: Value,
    #[serde(default,skip_serializing_if="Option::is_none")]
    epoch: Option<String>,
    #[serde(default)]
    registered_at: u64,
    #[serde(default,skip_serializing_if="Option::is_none")]
    device_id: Option<String>,
}

fn enabled() -> bool { std::env::var("MATRIX_PUSH_GATEWAY_URL").is_ok_and(|url| !url.is_empty()) }
fn valid_gateway(candidate: &str) -> bool {
    let Ok(configured) = std::env::var("MATRIX_PUSH_GATEWAY_URL") else { return false; };
    // Match the entire operator-configured HTTPS URL, not an origin prefix or
    // arbitrary port/path supplied by a client. The worker must also validate
    // DNS and redirects independently before doing any network I/O.
    configured==candidate && configured.starts_with("https://") && configured.ends_with("/_matrix/push/v1/notify")
        && !configured.contains(['@','?','#','\\']) && !configured.chars().any(char::is_whitespace)
}

fn disabled() -> Error { Error(StatusCode::NOT_FOUND,"M_UNRECOGNIZED","Push gateway is not configured") }
fn partition(user: &str) -> String { format!("pushers#{user}") }
fn owner_key(app_id: &str,pushkey: &str) -> String { digest(&format!("{}:{app_id}{pushkey}",app_id.len())) }

type Registration = BTreeMap<String,Pusher>;

async fn registrations(app: &App,user: &str) -> Result<(Option<String>,Registration)> {
    let Some(row) = app.read(&partition(user),"data").await? else { return Ok((None,Registration::new())); };
    let raw = text(&row,"json").ok_or_else(unavailable)?;
    Ok((Some(raw.to_owned()),serde_json::from_str(raw).map_err(|_|unavailable())?))
}

async fn owners(app: &App,id: &str) -> Result<(Option<String>,std::collections::BTreeSet<String>)> {
    let Some(row) = app.read("push-owners",id).await? else { return Ok((None,Default::default())); };
    let raw = text(&row,"json").ok_or_else(unavailable)?;
    Ok((Some(raw.to_owned()),serde_json::from_str(raw).map_err(|_|unavailable())?))
}

fn commit_row(app: &App,pk: &str,sk: &str,before: Option<String>,after: String) -> Result<TransactWriteItem> {
    let mut row = key(pk,sk);
    row.insert("json".into(),string(after));
    let put = Put::builder().table_name(&app.table).set_item(Some(row));
    let put = if let Some(before) = before {
        put.condition_expression("#json = :old").expression_attribute_names("#json","json").expression_attribute_values(":old",string(before))
    } else { put.condition_expression("attribute_not_exists(pk)") }.build().map_err(|_|unavailable())?;
    Ok(TransactWriteItem::builder().put(put).build())
}

pub(super) fn enqueue(app: &App,room: &str,event: &str,seq: u64) -> Result<Option<TransactWriteItem>> {
    if !enabled() || !std::env::var("MATRIX_PUSH_OUTBOX_ENABLED").is_ok_and(|v|v=="true") { return Ok(None); }
    let mut job = key("push-outbox",event);
    job.insert("room_id".into(),string(room));
    job.insert("seq".into(),number(seq));
    job.insert("expires".into(),number(now_ms()/1000+86_400));
    let put = Put::builder().table_name(&app.table).set_item(Some(job)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_|unavailable())?;
    Ok(Some(TransactWriteItem::builder().put(put).build()))
}

pub(super) async fn list(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if !enabled() { return Err(disabled()); }
    let (_,stored) = registrations(&app,&session.user).await?;
    let mut visible = Vec::new();
    for (id,pusher) in stored {
        let Some(device) = pusher.device_id.as_deref() else { continue; };
        if pusher.epoch==session.epoch && !app.device_revoked(&session.user,device).await? && owners(&app,&id).await?.1.contains(&session.user) {
            let mut value = serde_json::to_value(pusher).map_err(|_|unavailable())?;
            let fields = value.as_object_mut().ok_or_else(unavailable)?;
            fields.remove("epoch");
            fields.remove("registered_at");
            fields.remove("device_id");
            value["kind"] = json!("http");
            visible.push(value);
        }
    }
    Ok(Json(json!({"pushers":visible})))
}

pub(super) async fn set(State(app): State<Arc<App>>,headers: HeaderMap,Json(body): Json<Value>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if !enabled() { return Err(disabled()); }
    let field = |name: &str,max|body[name].as_str().filter(|value|!value.is_empty() && value.len()<=max && !value.chars().any(char::is_control)).ok_or_else(invalid);
    let app_id = field("app_id",64)?;
    let pushkey = field("pushkey",512)?;
    let id = owner_key(app_id,pushkey);
    let append = body.get("append").map(|value|value.as_bool().ok_or_else(invalid)).transpose()?.unwrap_or(false);
    let registration = match body.get("kind") {
        Some(Value::Null) => None,
        Some(value) if value=="http" => {
            let data = body["data"].as_object().ok_or_else(invalid)?;
            let url = data.get("url").and_then(Value::as_str).filter(|url|valid_gateway(url)).ok_or_else(invalid)?;
            if url.len()>512 || body["data"].to_string().len()>2048 { return Err(invalid()); }
            Some(Pusher {app_id:app_id.into(),pushkey:pushkey.into(),app_display_name:field("app_display_name",128)?.into(),
                device_display_name:field("device_display_name",128)?.into(),lang:field("lang",32)?.into(),
                profile_tag:body.get("profile_tag").filter(|value|!value.is_null()).map(|value|
                    value.as_str().filter(|tag|tag.len()<=64 && !tag.chars().any(char::is_control)).map(str::to_owned).ok_or_else(invalid)).transpose()?,
                data:body["data"].clone(),epoch:session.epoch.clone(),registered_at:now_ms(),device_id:Some(session.device.clone())})
        },
        _ => return Err(invalid()),
    };
    for attempt in 0..6 {
        let ((old_reg,mut stored),(old_owners,mut owning)) = tokio::try_join!(registrations(&app,&session.user),owners(&app,&id))?;
        if let Some(pusher) = &registration {
            let mut pusher = pusher.clone();
            if owning.contains(&session.user) {
                if let Some(prior) = stored.get(&id).filter(|prior|prior.epoch==session.epoch && prior.device_id==pusher.device_id && prior.registered_at>0) {
                    pusher.registered_at = prior.registered_at;
                }
            }
            if !append { owning.clear(); }
            owning.insert(session.user.clone());
            stored.insert(id.clone(),pusher);
        } else {
            let removed = stored.remove(&id).is_some();
            if !owning.remove(&session.user) && !removed { return Ok(Json(json!({}))); }
        }
        if stored.len()>MAX_PUSHERS || owning.len()>MAX_PUSHERS {
            return Err(Error(StatusCode::BAD_REQUEST,"M_LIMIT_EXCEEDED","Too many push registrations"));
        }
        let json = |value: &Registration|serde_json::to_string(value).map_err(|_|unavailable());
        let pusher = commit_row(&app,&partition(&session.user),"data",old_reg,json(&stored)?)?;
        let ownership = commit_row(&app,"push-owners",&id,old_owners,serde_json::to_string(&owning).map_err(|_|unavailable())?)?;
        if app.db().await.transact_write_items().transact_items(pusher).transact_items(ownership).send().await.is_ok() {
            return Ok(Json(json!({})));
        }
        app.auth(&headers).await?;
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    Err(unavailable())
}
