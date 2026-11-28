//! Disposable, non-federated fixture: exactly two users and one joined room.
mod device_keys;
mod to_device;
mod password;
mod accounts;
mod account_data;
mod rooms;
mod backup;
mod filters;
mod media;
mod typing;
mod receipts;
mod timestamp;
mod sliding;
mod verification;
mod redaction;
mod reactions;
mod pushers;

use argon2::{Argon2, PasswordHash, PasswordVerifier};
use aws_sdk_dynamodb::{Client, types::{AttributeValue as Av, Put, TransactWriteItem, Update}};
use axum::{Json, Router, extract::{Path, Query, State}, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::{get, put}};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::sync::{OnceCell, Semaphore};

type Item = HashMap<String, Av>;
type Result<T> = std::result::Result<T, Error>;
struct Error(StatusCode, &'static str, &'static str);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"errcode":self.1,"error":self.2}))).into_response()
    }
}
fn unavailable() -> Error { Error(StatusCode::SERVICE_UNAVAILABLE,"M_UNKNOWN","Fixture storage unavailable") }
fn invalid() -> Error { Error(StatusCode::BAD_REQUEST,"M_INVALID_PARAM","Invalid fixture request") }
fn forbidden() -> Error { Error(StatusCode::FORBIDDEN,"M_FORBIDDEN","Access denied") }
fn unknown_token() -> Error { Error(StatusCode::UNAUTHORIZED,"M_UNKNOWN_TOKEN","Unknown or expired access token") }
fn string(s: impl Into<String>) -> Av { Av::S(s.into()) }
fn number(n: u64) -> Av { Av::N(n.to_string()) }
fn text<'a>(item: &'a Item, key: &str) -> Option<&'a str> { item.get(key)?.as_s().ok().map(String::as_str) }
fn integer(item: &Item, key: &str) -> Option<u64> { item.get(key)?.as_n().ok()?.parse().ok() }
fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(B64.encode(bytes))
}
fn digest(s: &str) -> String { B64.encode(Sha256::digest(s.as_bytes())) }
fn key(pk: &str, sk: &str) -> Item { Item::from([("pk".into(), string(pk)), ("sk".into(), string(sk))]) }
fn member(user: &str) -> bool { matches!(user, "alice" | "bob") }

struct App { table: String, server: String, encrypted: bool, managed_users: bool, experimental_rooms: bool, fixture_enabled: bool, client: OnceCell<Client>, passwords: Arc<Semaphore>, login_queue: Arc<Semaphore> }
impl App {
    fn fixture_member(&self,user: &str) -> bool { self.fixture_enabled && member(user) }
    async fn db(&self) -> &Client {
        self.client.get_or_init(|| async { Client::new(crate::shared_aws_config().await) }).await
    }
    fn user_id(&self, user: &str) -> String { format!("@{user}:{}",self.server) }
    fn room_id(&self) -> String {
        let localpart = if self.encrypted { "dm-encrypted-fixture" } else { "dm-fixture" };
        format!("!{localpart}:{}",self.server)
    }
    fn room_partition(&self) -> &'static str { if self.encrypted { "room#encrypted" } else { "room" } }
    async fn read(&self, pk: &str, sk: &str) -> Result<Option<Item>> {
        Ok(self.db().await.get_item().table_name(&self.table).set_key(Some(key(pk,sk)))
            .consistent_read(true).send().await.map_err(|_| unavailable())?.item)
    }
    async fn head(&self, partition: &str) -> Result<u64> {
        self.read(partition, "head").await?.map_or(Ok(0), |row| integer(&row,"seq").ok_or_else(unavailable))
    }
    async fn credential(&self, user: &str) -> Result<Option<Item>> {
        if !self.managed_users { return self.read("account",user).await; }
        let Some(roster) = self.read("roster",user).await? else { return Ok(None); };
        let activation = text(&roster,"activation").ok_or_else(unavailable)?;
        Ok(self.read("credential",user).await?.filter(|row| text(row,"activation") == Some(activation)))
    }
    async fn auth(&self, headers: &HeaderMap) -> Result<Session> {
        let token = headers.get("authorization").ok_or(Error(StatusCode::UNAUTHORIZED,"M_MISSING_TOKEN","Missing access token"))?
            .to_str().ok().and_then(|s| s.strip_prefix("Bearer ")).filter(|s| s.len() == 43).ok_or_else(unknown_token)?;
        let id = digest(token);
        let row = self.read("session",&id).await?.ok_or_else(unknown_token)?;
        if integer(&row,"expires").unwrap_or(0) <= now_ms()/1000 { return Err(unknown_token()); }
        let field = |k| text(&row,k).map(str::to_owned).ok_or_else(unavailable);
        let user = field("user")?;
        let device = field("device")?;
        if self.device_revoked(&user,&device).await? { return Err(unknown_token()); }
        if self.managed_users {
            let current = self.credential(&user).await?.ok_or_else(unknown_token)?;
            let epoch = text(&current,"epoch").ok_or_else(unavailable)?;
            if text(&row,"epoch") != Some(epoch) { return Err(unknown_token()); }
        } else if !member(&user) { return Err(forbidden()); }
        Ok(Session { id, user, device, secret:field("cursor_secret")?, epoch:text(&row,"epoch").map(str::to_owned) })
    }
    fn active_device_check(&self,user: &str,device: &str) -> Result<TransactWriteItem> {
        let check = aws_sdk_dynamodb::types::ConditionCheck::builder().table_name(&self.table)
            .set_key(Some(key(&format!("devices#{user}"),device)))
            .condition_expression("attribute_not_exists(revoked_at)").build().map_err(|_|unavailable())?;
        Ok(TransactWriteItem::builder().condition_check(check).build())
    }
    async fn device_revoked(&self,user: &str,device: &str) -> Result<bool> {
        Ok(self.read(&format!("devices#{user}"),device).await?.is_some_and(|row| row.contains_key("revoked_at")))
    }
    async fn events(&self, partition: &str, after: u64, upper: u64, session: &Session) -> Result<Vec<Value>> {
        if after >= upper { return Ok(vec![]); }
        let mut events = Vec::new();
        let mut next = None;
        loop {
            let page = self.db().await.query().table_name(&self.table).consistent_read(true)
                .key_condition_expression("pk = :pk AND sk BETWEEN :lo AND :hi")
                .expression_attribute_values(":pk",string(partition))
                .expression_attribute_values(":lo",string(event_key(after + 1)))
                .expression_attribute_values(":hi",string(event_key(upper)))
                .set_exclusive_start_key(next).send().await.map_err(|_| unavailable())?;
            for row in page.items() {
                events.push(event_response(row,session)?);
            }
            next = page.last_evaluated_key.filter(|key| !key.is_empty());
            if next.is_none() { break; }
        }
        if events.len() as u64 != upper - after { return Err(unavailable()); }
        Ok(events)
    }
}
fn event_response(row: &Item,session: &Session) -> Result<Value> {
    let mut value: Value = serde_json::from_str(text(row,"json").ok_or_else(unavailable)?).map_err(|_|unavailable())?;
    if text(row,"txn_scope")==Some(&session.id) {
        value["unsigned"]["transaction_id"] = json!(text(row,"txn_id").ok_or_else(unavailable)?);
    }
    Ok(value)
}

fn event_key(seq: u64) -> String { format!("event#{seq:020}") }
struct Session { id: String, user: String, device: String, secret: String, epoch: Option<String> }
impl Session {
    fn mac(&self, kind: &str, seq: u64) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).expect("HMAC accepts any key length");
        mac.update(kind.as_bytes());
        mac.update(&seq.to_be_bytes());
        mac
    }
    fn cursor(&self, kind: &str, seq: u64) -> String { format!("{seq}.{}", B64.encode(self.mac(kind,seq).finalize().into_bytes())) }
    fn parse(&self, kind: &str, token: &str) -> Result<u64> {
        let (seq, tag) = token.split_once('.').filter(|_| token.len() <= 64).ok_or_else(invalid)?;
        let seq: u64 = seq.parse().map_err(|_| invalid())?;
        self.mac(kind,seq).verify_slice(&B64.decode(tag).map_err(|_| invalid())?).map_err(|_| invalid())?;
        Ok(seq)
    }
}

#[derive(Deserialize)]
struct Login { #[serde(rename="type")] kind: String, identifier: Option<Identifier>, user: Option<String>, password: String, device_id: Option<String>, initial_device_display_name: Option<String> }
#[derive(Deserialize)]
struct Identifier { #[serde(rename="type")] kind: String, user: String }
async fn login(State(app): State<Arc<App>>, Json(body): Json<Login>) -> Result<Json<Value>> {
    if body.kind != "m.login.password" || body.password.len() > 512 { return Err(forbidden()); }
    let user = match body.identifier {
        Some(id) if id.kind == "m.id.user" => id.user,
        Some(_) => return Err(forbidden()), None => body.user.ok_or_else(forbidden)?,
    };
    let user = user.strip_prefix('@').and_then(|s| s.strip_suffix(&format!(":{}",app.server))).unwrap_or(&user).to_ascii_lowercase();
    if user.is_empty() || user.len() > 64 || !user.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._=-".contains(&b))
        || (!app.managed_users && !member(&user)) { return Err(forbidden()); }
    let limited = || Error(StatusCode::TOO_MANY_REQUESTS,"M_LIMIT_EXCEEDED","Try again later");
    let queue = app.login_queue.clone().try_acquire_owned().map_err(|_| limited())?;
    let row = app.credential(&user).await?.ok_or_else(forbidden)?;
    let permit = tokio::time::timeout(Duration::from_secs(4),app.passwords.clone().acquire_owned()).await
        .map_err(|_| limited())?.map_err(|_| unavailable())?;
    let hash = text(&row,"password_hash").ok_or_else(unavailable)?.to_owned();
    let password = body.password;
    let valid = tokio::task::spawn_blocking(move || {
        let (_permit,_queue) = (permit,queue);
        PasswordHash::new(&hash).is_ok_and(|hash| Argon2::default().verify_password(password.as_bytes(), &hash).is_ok())
    }).await.map_err(|_| unavailable())?;
    if !valid { return Err(forbidden()); }
    let device = match body.device_id {
        Some(id) if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') => id,
        Some(_) => return Err(invalid()), None => random()?,
    };
    if body.initial_device_display_name.as_ref().is_some_and(|name|name.len()>255) { return Err(invalid()); }
    if app.device_revoked(&user,&device).await? { return Err(forbidden()); }
    let token = random()?;
    let epoch = text(&row,"epoch").map(str::to_owned);
    let mut row = key("session",&digest(&token));
    if app.managed_users {
        row.insert("epoch".into(),string(epoch.ok_or_else(unavailable)?));
    }
    row.extend([("user".into(), string(&user)), ("device".into(),string(&device)),
        ("cursor_secret".into(),string(random()?)), ("expires".into(), number(now_ms()/1000 + 86_400))]);
    let put = Put::builder().table_name(&app.table).set_item(Some(row)).condition_expression("attribute_not_exists(pk)")
        .build().map_err(|_|unavailable())?;
    let update = Update::builder().table_name(&app.table).set_key(Some(key(&format!("devices#{user}"),&device)))
        .condition_expression("attribute_not_exists(revoked_at)")
        .update_expression("SET last_seen_ts = :seen, display_name = if_not_exists(display_name, :display)")
        .expression_attribute_values(":seen",number(now_ms())).expression_attribute_values(":display",body.initial_device_display_name.map_or(Av::Null(true),string))
        .build().map_err(|_|unavailable())?;
    // Concurrent logins can reuse a device ID. Keep the existing display name.
    let write_token = random()?.chars().take(32).collect::<String>();
    let mut committed = false;
    for attempt in 0..6 {
        let result = app.db().await.transact_write_items().client_request_token(&write_token)
            .transact_items(TransactWriteItem::builder().put(put.clone()).build())
            .transact_items(TransactWriteItem::builder().update(update.clone()).build()).send().await;
        if result.is_ok() { committed = true; break; }
        tokio::time::sleep(Duration::from_millis(20*(attempt+1))).await;
    }
    if !committed { return Err(unavailable()); }
    Ok(Json(json!({"user_id":app.user_id(&user),"device_id":device,"access_token":token})))
}

async fn whoami(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    Ok(Json(json!({"user_id":app.user_id(&session.user),"device_id":session.device,"is_guest":false})))
}

async fn send(State(app): State<Arc<App>>, headers: HeaderMap, Path((room, kind, txn)): Path<(String,String,String)>, body: axum::body::Bytes) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition, experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let content_type = headers.get(axum::http::header::CONTENT_TYPE).and_then(|value|value.to_str().ok())
        .and_then(|value|value.split(';').next()).unwrap_or_default().trim();
    let is_json = content_type.eq_ignore_ascii_case("application/json")
        || content_type.to_ascii_lowercase().strip_prefix("application/").is_some_and(|subtype|subtype.ends_with("+json"));
    let sdk_control = experimental && (content_type.is_empty() || content_type.eq_ignore_ascii_case("text/plain"));
    let unsupported = || Error(StatusCode::UNSUPPORTED_MEDIA_TYPE,"M_BAD_JSON","Expected a JSON event body");
    if !is_json && !sdk_control { return Err(unsupported()); }
    let content: Value = serde_json::from_slice(&body).map_err(|_|Error(StatusCode::BAD_REQUEST,"M_BAD_JSON","Invalid JSON event body"))?;
    let control = experimental && verification::is_control(&kind,&content);
    // Some Matrix SDK releases serialize room verification messages to JSON
    // strings without declaring application/json. Limit the exception to them.
    if !is_json && !control { return Err(unsupported()); }
    let bounded_string = |field: &str, limit| content[field].as_str().is_some_and(|value| !value.is_empty() && value.len() <= limit);
    let reaction = experimental && kind=="m.reaction";
    let encrypted_relation = if experimental && kind=="m.room.encrypted" {reactions::relation_type(&content)} else {None};
    let valid_content = if control || reaction { true } else if app.encrypted || experimental {
        kind == "m.room.encrypted" && content["algorithm"] == "m.megolm.v1.aes-sha2"
            && bounded_string("ciphertext", 7800) && bounded_string("session_id", 128)
            && content.get("body").is_none()
    } else {
        kind == "m.room.message" && content["msgtype"] == "m.text" && bounded_string("body",4096)
    };
    if !valid_content || txn.is_empty() || txn.len() > 128 || content.to_string().len() > 8192 { return Err(invalid()); }
    let txn_key = if experimental { format!("{}#room#{}#{}",session.id,digest(&room),digest(&txn)) }
        else if app.encrypted { format!("{}#encrypted#{}",session.id,digest(&txn)) }
        else { format!("{}#{}",session.id,digest(&txn)) };
    let event_id = format!("${}", random()?);
    for attempt in 0..5 {
        if let Some(row) = app.read("txn", &txn_key).await? {
            return Ok(Json(json!({"event_id":text(&row,"event_id").ok_or_else(unavailable)?})));
        }
        let head = app.head(&partition).await?;
        let seq = head.checked_add(1).ok_or_else(unavailable)?;
        let timestamp = now_ms();
        let metadata = control || reaction;
        let update = Update::builder().table_name(&app.table).set_key(Some(key(&partition,"head")))
            .update_expression(if metadata {"SET seq = :next"} else {"SET seq = :next, bump_stamp = :bump"})
            .condition_expression(if head == 0 { "attribute_not_exists(pk)" } else { "seq = :old" })
            .expression_attribute_values(":next", number(seq));
        let update = if metadata { update } else { update.expression_attribute_values(":bump",number(timestamp)) };
        let update = if head == 0 { update } else { update.expression_attribute_values(":old",number(head)) };
        let mut event = key(&partition, &event_key(seq));
        let payload = json!({"type":kind,"content":content,"event_id":event_id,"sender":app.user_id(&session.user),"origin_server_ts":timestamp});
        event.insert("json".into(), string(payload.to_string()));
        event.insert("txn_scope".into(), string(&session.id));
        event.insert("txn_id".into(), string(&txn));
        let mut txn_row = key("txn", &txn_key);
        txn_row.insert("event_id".into(), string(&event_id));
        let put = |row| Put::builder().table_name(&app.table).set_item(Some(row))
            .condition_expression("attribute_not_exists(pk)").build().map_err(|_| unavailable());
        let mut request = app.db().await.transact_write_items()
            .transact_items(TransactWriteItem::builder().update(update.build().map_err(|_| unavailable())?).build())
            .transact_items(TransactWriteItem::builder().put(put(event)?).build())
            .transact_items(TransactWriteItem::builder().put(put(txn_row)?).build())
            .transact_items(app.active_device_check(&session.user,&session.device)?);
        let mut thread_root = None;
        if experimental {
            let id = ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?;
            match encrypted_relation {
                Some("m.replace") => {
                    let (actions,inherited) = reactions::authorize_edit(&app,&session,&partition,&content).await?;
                    thread_root = inherited;
                    for action in actions { request = request.transact_items(action); }
                    request = request.transact_items(reactions::index(&app,&partition,&content,seq)?);
                },
                Some("m.thread") => {
                    thread_root = content["m.relates_to"]["event_id"].as_str().map(str::to_owned);
                    for action in reactions::authorize_thread(&app,&session,&partition,&content).await? {
                        request = request.transact_items(action);
                    }
                    request = request.transact_items(reactions::index(&app,&partition,&content,seq)?)
                        .transact_items(reactions::thread_activity(&app,&partition,&content,seq,&event_id)?);
                },
                _ => {},
            }
            if reaction {
                let (target,inherited) = reactions::authorize(&app,&session,&partition,&content).await?;
                thread_root = inherited;
                let slot = match reactions::reserve(&app,&partition,&payload).await {
                    Ok(slot) => slot,
                    Err(error @ Error(_,"M_DUPLICATE_ANNOTATION",_)) => {
                        if let Some(row) = app.read("txn",&txn_key).await? {
                            return Ok(Json(json!({"event_id":text(&row,"event_id").ok_or_else(unavailable)?})));
                        }
                        return Err(error);
                    },
                    Err(error) => return Err(error),
                };
                request = request.transact_items(target).transact_items(slot)
                    .transact_items(reactions::index(&app,&partition,&content,seq)?);
            }
            if control {
                for action in verification::authorize(&app,&session,&id,&partition,&kind,&content).await? {
                    request = request.transact_items(action);
                }
            }
            request = request.transact_items(rooms::membership_check(&app,&id,&session.user)?)
                .transact_items(rooms::can_send(&app,&partition,&session.user).await?)
                .transact_items(timestamp::index(&app,&partition,seq,&payload)?);
        }
        if experimental && kind=="m.room.encrypted" && encrypted_relation!=Some("m.replace") {
            if let Some(job) = pushers::enqueue(&app,&room,&event_id,seq)? { request = request.transact_items(job); }
        }
        let result = request.transact_items(receipts::index_action_with_thread(&app,&partition,&event_id,seq,thread_root.as_deref())?).send().await;
        if result.is_ok() { return Ok(Json(json!({"event_id":event_id}))); }
        app.auth(&headers).await?;
        if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
        tokio::time::sleep(Duration::from_millis(20 * (attempt + 1))).await;
    }
    // A timed-out commit may have succeeded. Use the durable result, never a guessed success.
    if let Some(row) = app.read("txn", &txn_key).await? {
        return Ok(Json(json!({"event_id":text(&row,"event_id").ok_or_else(unavailable)?})));
    }
    Err(unavailable())
}

#[derive(Deserialize)]
struct SyncQuery { since: Option<String>, timeout: Option<u64>, full_state: Option<bool>, filter: Option<String> }
fn room_state(app: &App) -> Vec<Value> {
    let alice = app.user_id("alice");
    let event = |id: &str, kind: &str, state_key: &str, sender: &str, content: Value| json!({
        "type":kind,"state_key":state_key,"sender":sender,"content":content,
        "event_id":format!("$fixture-{id}"),"origin_server_ts":0
    });
    let bob = app.user_id("bob");
    let mut events = vec![event("create","m.room.create","",&alice,json!({"creator":alice,"room_version":rooms::ROOM_VERSION,"m.federate":false})),
        event("alice","m.room.member",&alice,&alice,json!({"membership":"join","displayname":"Alice"})),
        event("bob","m.room.member",&bob,&bob,json!({"membership":"join","displayname":"Bob"})),
        event("name","m.room.name","",&alice,json!({"name":"Alice & Bob (test only)"}))];
    if app.encrypted {
        events.push(event("encryption","m.room.encryption","",&alice,json!({"algorithm":"m.megolm.v1.aes-sha2"})));
        for state in &mut events {
            if let Some(id) = state["event_id"].as_str() { state["event_id"] = json!(format!("{id}-encrypted")); }
        }
    }
    events
}
async fn authorized_room_state(app: &App, headers: &HeaderMap, room: &str) -> Result<Vec<Value>> {
    let session = app.auth(headers).await?;
    let (_,experimental) = rooms::authorized_partition(app,&session,room).await?;
    let events = if experimental { rooms::state(app,&session,room).await? } else { room_state(app) };
    // Match history and membership reads: revalidate after gathering state so
    // a concurrent device revocation or room removal can deny the response.
    app.auth(headers).await?;
    if experimental { rooms::authorized_partition(app,&session,room).await?; }
    Ok(events)
}

async fn state_all(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>) -> Result<Json<Value>> {
    Ok(Json(json!(authorized_room_state(&app,&headers,&room).await?)))
}

#[derive(Deserialize)]
struct MemberQuery { at: Option<String>, membership: Option<String>, not_membership: Option<String> }

async fn members(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>, Query(query): Query<MemberQuery>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let at = query.at.as_deref().map(|token|history_boundary(&app,&session,&room,experimental,token)).transpose()?;
    if let Some(at) = at { if at>app.head(&partition).await? { return Err(invalid()); } }
    let events = if !experimental { fixture_members(&app) }
        else if let Some(at) = at { rooms::membership_snapshot(&app,&room,&partition,at).await? }
        else { rooms::members(&app,&session,&room).await? };
    // When both are supplied, Matrix combines the inclusion and exclusion with OR.
    let mut chunk = Vec::new();
    for mut event in events {
        let status = event["content"]["membership"].as_str();
        if (query.membership.is_some() || query.not_membership.is_some())
            && !query.membership.as_deref().is_some_and(|required|status==Some(required))
            && !query.not_membership.as_deref().is_some_and(|excluded|status!=Some(excluded)) { continue; }
        event["room_id"] = json!(&room);
        chunk.push(event);
    }
    app.auth(&headers).await?;
    if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
    Ok(Json(json!({"chunk":chunk})))
}

fn fixture_members(app: &App) -> Vec<Value> {
    room_state(app).into_iter().filter(|event|event["type"]=="m.room.member").collect()
}

async fn joined_members(State(app): State<Arc<App>>,headers: HeaderMap,Path(room): Path<String>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (_,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let events = if experimental { rooms::members(&app,&session,&room).await? } else { fixture_members(&app) };
    let mut joined = serde_json::Map::new();
    for event in events {
        if event["content"]["membership"]!="join" { continue; }
        let id = event["state_key"].as_str().ok_or_else(unavailable)?;
        joined.insert(id.to_owned(),json!({"display_name":event["content"]["displayname"],"avatar_url":event["content"]["avatar_url"]}));
    }
    app.auth(&headers).await?;
    if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
    Ok(Json(json!({"joined":joined})))
}

async fn state_content(app: &App, headers: &HeaderMap,room: &str,kind: &str, key: &str) -> Result<Json<Value>> {
    authorized_room_state(app,headers,room).await?.into_iter()
        .find(|event| event["type"] == kind && event["state_key"] == key)
        .map(|event| Json(event["content"].clone()))
        .ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Room state event does not exist"))
}

async fn state_default(State(app): State<Arc<App>>, headers: HeaderMap, Path((room, kind)): Path<(String,String)>) -> Result<Json<Value>> {
    state_content(&app,&headers,&room,&kind,"").await
}

async fn state_keyed(State(app): State<Arc<App>>, headers: HeaderMap, Path((room, kind, key)): Path<(String,String,String)>) -> Result<Json<Value>> {
    state_content(&app,&headers,&room,&kind,&key).await
}

async fn sync(State(app): State<Arc<App>>, headers: HeaderMap, Query(query): Query<SyncQuery>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let options = filters::sync_options(&app,&session,query.filter.as_deref()).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(query.timeout.unwrap_or(0).min(5000));
    loop {
        let response = sync_once(&app,&session,&headers,&query,&options).await?;
        let now = tokio::time::Instant::now();
        if query.full_state.unwrap_or(false)
            || query.since.as_deref().is_none_or(|since|response.0["next_batch"].as_str()!=Some(since))
            || now>=deadline { return Ok(response); }
        // Poll durable state so this works across Lambda environments without a
        // process-local signal. This is a bounded fallback, not the AppSync path.
        tokio::time::sleep_until((now+Duration::from_millis(750)).min(deadline)).await;
    }
}

async fn sync_once(app: &App,session: &Session,headers: &HeaderMap,query: &SyncQuery,options: &filters::Options) -> Result<Json<Value>> {
    let timeline_limit = options.timeline_limit;
    let fixture_member = app.fixture_member(&session.user);
    if !fixture_member && !app.experimental_rooms {
        let mut prior = rooms::Positions::new();
        let mut data_since = 0;
        let data = account_data::snapshot(app,&session.user).await?;
        if let Some(token) = query.since.as_deref() {
            let mut parts = token.split('~');
            session.parse("unjoined",parts.next().ok_or_else(invalid)?)?;
            prior = rooms::decode(session,parts.next())?;
            data_since = parts.next().map(|s|session.parse("account-data",s)).transpose()?.unwrap_or(0);
            if parts.next().is_some() || data_since>data.seq { return Err(invalid()); }
        }
        let full = query.since.is_none() || query.full_state.unwrap_or(false);
        let (mut join,invite,left,positions) = rooms::sync_snapshot(app,session,&prior,full,timeline_limit,options.lazy_members).await?;
        app.auth(headers).await?;
        data.filter_timeline(&mut join);
        options.filter_members(&mut join,&app.user_id(&session.user),&prior,full);
        let next = format!("{}~{}~{}",session.cursor("unjoined",0),rooms::encode(session,&positions)?,session.cursor("account-data",data.seq));
        let mut account_data = data.add_to_sync(data_since,&mut join,|room|positions.contains_key(room));
        if query.since.is_none() { add_default_push_rules(app,session,&mut account_data)?; }
        return Ok(Json(json!({"next_batch":next,"rooms":{"join":join,"invite":invite,"leave":left},"account_data":account_data})));
    }
    let initial = query.since.is_none();
    let full = initial || query.full_state.unwrap_or(false);
    let cursor_kind = if !fixture_member { "unjoined" } else if app.encrypted { "sync-encrypted" } else { "sync" };
    let (since, inbox_since, directory_since, prior, data_since, typing_prior) = match query.since.as_deref() {
        None => (0,0,0,rooms::Positions::new(),0,typing::Snapshot::new()),
        Some(token) if !fixture_member && token.split('~').count() <= 2 => {
            let (base,extension) = token.split_once('~').map_or((token,None),|(a,b)|(a,Some(b)));
            session.parse(cursor_kind,base)?;
            (0,0,0,rooms::decode(session,extension)?,0,typing::Snapshot::new())
        },
        Some(token) => {
            let mut parts = token.split('~');
            let room = session.parse(cursor_kind,parts.next().ok_or_else(invalid)?)?;
            let inbox = parts.next().map(|part| session.parse("inbox",part)).transpose()?.unwrap_or(0);
            let devices = parts.next().map(|part| session.parse("directory",part)).transpose()?.unwrap_or(0);
            let prior = rooms::decode(session,parts.next())?;
            let data_since = parts.next().map(|s|session.parse("account-data",s)).transpose()?.unwrap_or(0);
            let typing_prior = typing::decode(session,parts.next())?;
            if parts.next().is_some() { return Err(invalid()); }
            (room,inbox,devices,prior,data_since,typing_prior)
        },
    };
    let fixture_head = || async { if fixture_member { app.head(app.room_partition()).await } else { Ok(0) } };
    let heads = || async { tokio::try_join!(fixture_head(),to_device::head(app,session),device_keys::head(app),account_data::snapshot(app,&session.user)) };
    let (head,inbox_head,directory_head,data) = heads().await?;
    if since > head || inbox_since > inbox_head || directory_since > directory_head || data_since > data.seq { return Err(invalid()); }
    let after = since.max(head.saturating_sub(timeline_limit.unwrap_or(50).min(50)));
    let fixture = if fixture_member && (full || head > since) {
        json!({app.room_id():{
            "state":{"events":if full { room_state(&app) } else { vec![] }},
            "timeline":{"events":app.events(app.room_partition(),after,head,session).await?,"limited":after > since,"prev_batch":session.cursor("back",after)}
        }})
    } else { json!({}) };
    let (inbox_end,events) = to_device::batch(app,session,inbox_since,inbox_head).await?;
    let (count,unused_fallback) = device_keys::counts(app,session).await?;
    let (mut joined,mut invited,mut left,positions) = rooms::sync_snapshot(app,session,&prior,full,timeline_limit,options.lazy_members).await?;
    joined.extend(fixture.as_object().ok_or_else(unavailable)?.clone());
    data.filter_timeline(&mut joined);
    options.filter_members(&mut joined,&app.user_id(&session.user),&prior,full);
    let mut typing_next = typing::sync(app,session,&typing_prior,&positions,fixture_member,&mut joined).await?;
    invited.retain(|_,entry|entry["invite_state"]["events"].as_array().is_some_and(|state|data.allows_invite(state)));
    rooms::changed_memberships(&mut invited,&mut left,&typing_prior,&mut typing_next,full);
    let directory_changed = directory_head > directory_since || positions.keys().any(|room| !prior.contains_key(room));
    let (changed,device_left) = if app.experimental_rooms {
        // The global directory generation tracks key writes. Membership loss
        // and roster suspension can change the peer set without a key write.
        let key = typing::marker("classic-sync:device-peers");
        let peers = rooms::key_peers(app,&session.user).await?;
        let previous = typing_prior.get(&key).map(|value|value.split(',').collect::<std::collections::BTreeSet<_>>());
        let changed = peers.iter().filter(|user|directory_changed || previous.as_ref().is_none_or(|prior|!prior.contains(user.as_str())))
            .map(|user|app.user_id(user)).collect::<Vec<_>>();
        let device_left = previous.into_iter().flatten().filter(|user|!peers.contains(*user)).map(|user|app.user_id(user)).collect::<Vec<_>>();
        typing_next.insert(key,peers.into_iter().collect::<Vec<_>>().join(","));
        (changed,device_left)
    } else {
        let changed = if directory_changed { rooms::key_peers(app,&session.user).await?.iter().map(|user|app.user_id(user)).collect() } else { vec![] };
        (changed,vec![])
    };
    app.auth(headers).await?;
    // Store all inbox entries in the disposable fixture. Only a client that
    // received the response can advance its signed position. No TTL or garbage collection.
    let cursor = format!("{}~{}~{}~{}~{}~{}",session.cursor(cursor_kind,head),session.cursor("inbox",inbox_end),session.cursor("directory",directory_head),rooms::encode(session,&positions)?,session.cursor("account-data",data.seq),typing::encode(session,&typing_next)?);
    let mut account_data = data.add_to_sync(data_since,&mut joined,|room|positions.contains_key(room) || (fixture_member && room==app.room_id()));
    if initial { add_default_push_rules(app,session,&mut account_data)?; }
    Ok(Json(json!({"next_batch":cursor,"rooms":{"join":joined,"invite":invited,"leave":left},"account_data":account_data,"to_device":{"events":events},"device_lists":{"changed":changed,"left":device_left},"device_one_time_keys_count":{"signed_curve25519":count},"device_unused_fallback_key_types":unused_fallback})))
}

fn add_default_push_rules(app: &App,session: &Session,data: &mut Value) -> Result<()> {
    let events = data["events"].as_array_mut().ok_or_else(unavailable)?;
    if !events.iter().any(|event|event["type"]=="m.push_rules") {
        let rules = accounts::default_push_rules(app,session)?;
        events.push(json!({"type":"m.push_rules","content":rules}));
    }
    Ok(())
}

fn history_position(app: &App,session: &Session,room: &str,experimental: bool,token: &str) -> Result<u64> {
    let mut parts = token.splitn(7,'~');
    let base = parts.next().ok_or_else(invalid)?;
    let fixture = app.fixture_member(&session.user);
    let kind = if !fixture {"unjoined"} else if app.encrypted {"sync-encrypted"} else {"sync"};
    let seq = session.parse(kind,base)?;
    let rest = parts.collect::<Vec<_>>();
    if !(3..=5).contains(&rest.len()) { return Err(invalid()); }
    session.parse("inbox",rest[0])?;
    session.parse("directory",rest[1])?;
    let positions = rooms::decode(session,Some(rest[2]))?;
    if let Some(data) = rest.get(3) { session.parse("account-data",data)?; }
    typing::decode(session,rest.get(4).copied())?;
    if experimental { positions.get(room).copied().ok_or_else(invalid) } else { Ok(seq) }
}

fn history_boundary(app: &App,session: &Session,room: &str,experimental: bool,token: &str) -> Result<u64> {
    let backward = if experimental {format!("back:{room}")} else {"back".into()};
    session.parse(&backward,token).or_else(|_|session.parse(&format!("forward:{room}"),token))
        .or_else(|_|history_position(app,session,room,experimental,token))
}

#[derive(Deserialize)]
struct Messages { from: Option<String>, to: Option<String>, dir: String, limit: Option<u64>, filter: Option<String> }
async fn messages(State(app): State<Arc<App>>, headers: HeaderMap, Path(room): Path<String>, Query(query): Query<Messages>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition, experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let backwards = match query.dir.as_str() { "b" => true, "f" => false, _ => return Err(invalid()) };
    let scope = if experimental || !backwards {
        format!("{}:{room}",if backwards {"back"} else {"forward"})
    } else { "back".into() };
    let head = app.head(&partition).await?;
    // Both directions describe the same gap between events.
    let position = |token: &str| history_boundary(&app,&session,&room,experimental,token);
    let from = query.from.as_deref().map(position).transpose()?.unwrap_or(if backwards {head} else {0});
    let to = query.to.as_deref().map(position).transpose()?.unwrap_or(if backwards {0} else {head});
    if from>head || to>head { return Err(invalid()); }
    let filter = filters::RoomEventFilter::parse(query.filter.as_deref())?;
    let limit = filter.limit(query.limit);
    let (lower,upper) = if backwards { (from.saturating_sub(limit).max(to.min(from)),from) }
        else { (from,from.saturating_add(limit).min(to.max(from))) };
    let mut events = app.events(&partition,lower,upper,&session).await?;
    let mut senders = std::collections::BTreeMap::new();
    let mut seq = lower;
    // Advance across the scanned range even when the filter produces an empty page.
    events.retain(|event| {
        seq += 1;
        let included = filter.matches(event,&room);
        if included && filter.lazy_load_members {
            if let Some(sender) = event["sender"].as_str() { senders.insert(sender.to_owned(),seq); }
        }
        included
    });
    if experimental { bundle_page(&app,&session,&partition,Some(&room),head,&mut events).await?; }
    let mut state = if !filter.lazy_load_members { vec![] } else if experimental {
        rooms::members_at(&app,&partition,&senders).await?
    } else {
        room_state(&app).into_iter().filter(|event|event["type"]=="m.room.member" && event["state_key"].as_str().is_some_and(|id|senders.contains_key(id))).collect()
    };
    for event in &mut state { event["room_id"] = json!(&room); }
    // /messages returns room events; /sync instead identifies the room by map key.
    for event in &mut events { event["room_id"] = json!(&room); }
    if backwards { events.reverse(); }
    let mut response = json!({"start":session.cursor(&scope,from),"chunk":events});
    if filter.lazy_load_members { response["state"] = json!(state); }
    let end = if backwards {lower} else {upper};
    if end!=from && ((backwards && end>to) || (!backwards && end<to)) {
        response["end"] = json!(session.cursor(&scope,end));
    }
    app.auth(&headers).await?;
    if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
    Ok(Json(response))
}

async fn indexed_event(app: &App,session: &Session,partition: &str,id: &str) -> Result<(u64,Value)> {
    ruma_common::EventId::parse(id).map_err(|_|invalid())?;
    let row = app.read(partition,&format!("id#{id}")).await?.ok_or(Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Room event not found"))?;
    let seq = integer(&row,"seq").filter(|seq|*seq>0).ok_or_else(unavailable)?;
    let row = app.read(partition,&event_key(seq)).await?.ok_or_else(unavailable)?;
    let value = event_response(&row,session)?;
    if value["event_id"] != id { return Err(unavailable()); }
    Ok((seq,value))
}

async fn event(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,event)): Path<(String,String)>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let (_,mut value) = indexed_event(&app,&session,&partition,&event).await?;
    if experimental { add_relation_bundles(&app,&session,&partition,Some(&room),u64::MAX,&mut value).await?; }
    app.auth(&headers).await?;
    if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
    value["room_id"] = json!(room);
    Ok(Json(value))
}

async fn add_relation_bundles(app: &App,session: &Session,partition: &str,room: Option<&str>,upper: u64,event: &mut Value) -> Result<()> {
    let (thread,replacement) = reactions::bundles(app,session,partition,event,upper).await?;
    if let Some(mut bundle) = thread {
        if let Some(room) = room {
            bundle["latest_event"]["room_id"] = json!(room);
            if let Some(edit) = bundle["latest_event"].get_mut("unsigned").and_then(|value|value.get_mut("m.relations")).and_then(|value|value.get_mut("m.replace")) {
                edit["room_id"] = json!(room);
            }
        }
        event["unsigned"]["m.relations"]["m.thread"] = bundle;
    }
    if let Some(mut replacement) = replacement {
        if let Some(room) = room { replacement["room_id"] = json!(room); }
        event["unsigned"]["m.relations"]["m.replace"] = replacement;
    }
    Ok(())
}

async fn bundle_page(app: &App,session: &Session,partition: &str,room: Option<&str>,upper: u64,events: &mut [Value]) -> Result<()> {
    use futures_util::{StreamExt,TryStreamExt,stream};
    let mut reads = Vec::with_capacity(events.len());
    for event in events { reads.push(add_relation_bundles(app,session,partition,room,upper,event)); }
    stream::iter(reads).buffer_unordered(4).try_for_each(|()|async {Ok(())}).await
}

#[derive(Deserialize)]
struct ContextQuery { limit: Option<u64>, filter: Option<String> }

async fn context(State(app): State<Arc<App>>,headers: HeaderMap,Path((room,id)): Path<(String,String)>,Query(query): Query<ContextQuery>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    let (partition,experimental) = rooms::authorized_partition(&app,&session,&room).await?;
    let filter = filters::RoomEventFilter::parse(query.filter.as_deref())?;
    let (seq,mut target) = indexed_event(&app,&session,&partition,&id).await?;
    let head = app.head(&partition).await?;
    if seq>head { return Err(unavailable()); }
    let limit = filter.limit(query.limit);
    let mut after_count = (head-seq).min(limit.div_ceil(2));
    let before_count = (seq-1).min(limit-after_count);
    after_count = (head-seq).min(limit-before_count);
    let from = seq-1-before_count;
    let to = seq+after_count;
    let (mut before,mut after) = tokio::try_join!(app.events(&partition,from,seq-1,&session),app.events(&partition,seq,to,&session))?;
    let state_position = seq + after.iter().rposition(|event|filter.matches(event,&room)).map_or(0,|offset|offset as u64+1);
    before.retain(|event|filter.matches(event,&room));
    after.retain(|event|filter.matches(event,&room));
    let mut state = if experimental {
        let id = ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?;
        rooms::state_at(&app,&id,state_position).await?
    } else {room_state(&app)};
    state.retain(|event|filter.matches(event,&room));
    if filter.lazy_load_members {
        let mut senders = std::collections::HashSet::from([app.user_id(&session.user)]);
        for event in before.iter().chain(std::iter::once(&target)).chain(after.iter()) {
            if let Some(sender) = event["sender"].as_str() { senders.insert(sender.into()); }
        }
        state.retain(|event|event["type"]!="m.room.member" || event["state_key"].as_str().is_some_and(|id|senders.contains(id)));
    }
    if experimental {
        add_relation_bundles(&app,&session,&partition,Some(&room),head,&mut target).await?;
        bundle_page(&app,&session,&partition,Some(&room),head,&mut before).await?;
        bundle_page(&app,&session,&partition,Some(&room),head,&mut after).await?;
    }
    before.reverse();
    for event in before.iter_mut().chain(std::iter::once(&mut target)).chain(after.iter_mut()).chain(state.iter_mut()) { event["room_id"] = json!(&room); }
    app.auth(&headers).await?;
    if experimental { rooms::authorized_partition(&app,&session,&room).await?; }
    let backward_scope = if experimental {format!("back:{room}")} else {"back".into()};
    Ok(Json(json!({"event":target,"events_before":before,"events_after":after,"state":state,
        "start":session.cursor(&backward_scope,from),"end":session.cursor(&format!("forward:{room}"),to)})))
}

pub(crate) fn router(table: String, server: String) -> Router {
    let encrypted = std::env::var("MATRIX_DM_ENCRYPTED").is_ok_and(|value| value == "true");
    let managed_users = std::env::var("MATRIX_MANAGED_USERS").is_ok_and(|value| value == "true");
    let experimental_rooms = managed_users && std::env::var("MATRIX_EXPERIMENTAL_ROOMS").is_ok_and(|v| v == "true");
    let fixture_enabled = !managed_users || !std::env::var("MATRIX_DISABLE_DM_FIXTURE").is_ok_and(|v|v=="true");
    let advertise_sliding = experimental_rooms && (
        cfg!(debug_assertions) && std::env::var("MATRIX_TEST_ADVERTISE_SLIDING_SYNC").is_ok_and(|value|value=="true")
        || server.ends_with(".cloudfront.net") && std::env::var("MATRIX_STAGING_ADVERTISE_SLIDING_SYNC").is_ok_and(|value|value=="true")
        || !fixture_enabled && std::env::var("MATRIX_ADVERTISE_SIMPLIFIED_SLIDING_SYNC").is_ok_and(|value|value=="true")
    );
    let state = Arc::new(App {table,server,encrypted,managed_users,experimental_rooms,fixture_enabled,client:OnceCell::new(),passwords:Arc::new(Semaphore::new(2)),login_queue:Arc::new(Semaphore::new(8))});
    let state_route = if experimental_rooms { get(state_default).put(rooms::put_state) } else { get(state_default) };
    let api = device_keys::routes().merge(backup::routes())
        .route("/login", get(|| async { Json(json!({"flows":[{"type":"m.login.password"}]})) }).post(login))
        // Managed accounts are issued out of band, never through client UIA.
        .route("/register", axum::routing::post(|| async { Error(StatusCode::FORBIDDEN,"M_FORBIDDEN","Registration is disabled") }))
        .route("/account/whoami", get(whoami))
        .route("/capabilities",get(accounts::capabilities))
        .route("/account/password", axum::routing::post(password::change))
        .route("/logout", axum::routing::post(accounts::logout))
        .route("/logout/all", axum::routing::post(accounts::logout_all))
        .route("/profile/{user}", get(accounts::profile))
        .route("/profile/{user}/displayname", get(accounts::display_name))
        .route("/user_directory/search",axum::routing::post(accounts::directory_search))
        .route("/joined_rooms", get(accounts::joined_rooms))
        .route("/pushrules",get(accounts::push_rules))
        .route("/pushrules/",get(accounts::push_rules))
        .route("/pushrules/global/room/{room}",put(accounts::set_room_rule).delete(accounts::delete_room_rule))
        .route("/pushrules/global/override/{room}",put(accounts::set_room_override).delete(accounts::delete_room_override))
        .route("/pushers",get(pushers::list))
        .route("/pushers/set",axum::routing::post(pushers::set))
        .route("/user/{user}/filter",axum::routing::post(filters::create))
        .route("/user/{user}/filter/{id}",get(filters::get_filter))
        .route("/devices",get(accounts::devices))
        .route("/delete_devices",axum::routing::post(accounts::delete_devices))
        .route("/devices/{device}",get(accounts::device).put(accounts::update_device).delete(accounts::delete_device))
        .route("/user/{user}/account_data/{kind}",get(account_data::get_global).put(account_data::set_global))
        .route("/user/{user}/rooms/{room}/account_data/{kind}",get(account_data::get_room).put(account_data::set_room))
        .route("/user/{user}/rooms/{room}/tags",get(account_data::get_tags))
        .route("/user/{user}/rooms/{room}/tags/{tag}",put(account_data::set_tag).delete(account_data::delete_tag))
        .route("/sync", get(sync))
        // A Megolm session share contains a separate Olm ciphertext per device.
        .route("/sendToDevice/{kind}/{txn}", put(to_device::send)
            .layer(axum::extract::DefaultBodyLimit::max(128*1024)))
        .route("/rooms/{room}/send/{kind}/{txn}", put(send))
        .route("/rooms/{room}/messages", get(messages))
        .route("/rooms/{room}/event/{event}",get(event))
        .route("/rooms/{room}/context/{event}",get(context))
        .route("/rooms/{room}/typing/{user}",put(typing::set))
        .route("/rooms/{room}/receipt/{kind}/{event}",axum::routing::post(receipts::set))
        .route("/rooms/{room}/read_markers",axum::routing::post(receipts::set_markers))
        .route("/rooms/{room}/members", get(members))
        .route("/rooms/{room}/joined_members",get(joined_members))
        .route("/rooms/{room}/state", get(state_all))
        .route("/rooms/{room}/state/{kind}", state_route.clone())
        .route("/rooms/{room}/state/{kind}/", state_route)
        .route("/rooms/{room}/state/{kind}/{key}", get(state_keyed));
    let api = if experimental_rooms {
        use axum::routing::post;
        api.route("/createRoom",post(rooms::create))
            .route("/rooms/{room}/invite",post(rooms::invite))
            .route("/rooms/{room}/join",post(rooms::join))
            .route("/rooms/{room}/leave",post(rooms::leave))
            .route("/rooms/{room}/forget",post(rooms::forget))
            .route("/rooms/{room}/redact/{event}/{txn}",put(redaction::redact))
            .route("/rooms/{room}/kick",post(rooms::kick))
            .route("/rooms/{room}/ban",post(rooms::ban))
            .route("/rooms/{room}/unban",post(rooms::unban))
            .route("/join/{room}",post(rooms::join))
    } else { api };
    use axum::http::{Method,header};
    use tower_http::cors::{Any,CorsLayer};
    // Matrix browser clients use Bearer headers, not cross-origin cookies.
    let cors = CorsLayer::new().allow_origin(Any)
        .allow_methods([Method::GET,Method::HEAD,Method::POST,Method::PUT,Method::PATCH,Method::DELETE,Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION,header::CONTENT_TYPE,header::ACCEPT,header::HeaderName::from_static("x-requested-with")])
        .expose_headers([header::CONTENT_DISPOSITION,header::CONTENT_LENGTH])
        .max_age(Duration::from_secs(600));
    let advertise_media = std::env::var("MATRIX_DM_MEDIA_BUCKET").is_ok_and(|value|!value.is_empty());
    let router = Router::new().merge(media::routes())
        .route("/.well-known/matrix/client",get(accounts::discovery))
        .route("/_matrix/client/versions", get(move || async move {
            let mut versions = json!({"versions":["v1.1"]});
            // Ruma clients can select authenticated downloads by feature
            // without this server claiming full Matrix v1.11 support.
            if advertise_media { versions["unstable_features"]["org.matrix.msc3916.stable"] = json!(true); }
            if advertise_sliding { versions["unstable_features"]["org.matrix.simplified_msc3575"] = json!(true); }
            Json(versions)
        }))
        .route("/_matrix/client/v1/rooms/{room}/timestamp_to_event",get(timestamp::lookup))
        .route("/_matrix/client/v1/rooms/{room}/threads",get(reactions::threads))
        .route("/_matrix/client/v1/rooms/{room}/relations/{event}",get(reactions::list))
        .route("/_matrix/client/v1/rooms/{room}/relations/{event}/{relation}",get(reactions::list_relation))
        .route("/_matrix/client/v1/rooms/{room}/relations/{event}/{relation}/{kind}",get(reactions::list_type))
        .route("/_matrix/client/unstable/org.matrix.simplified_msc3575/sync",axum::routing::post(sliding::sync))
        .nest("/_matrix/client/v3", api.clone()).nest("/_matrix/client/r0", api)
        .fallback(|| async { Error(StatusCode::NOT_FOUND,"M_UNRECOGNIZED","Not implemented by the DM fixture") })
        .layer(axum::extract::DefaultBodyLimit::max(16*1024))
        .layer(cors)
        .with_state(state);
    #[cfg(debug_assertions)]
    if std::env::var_os("MATRIX_DM_TRACE_LOCAL").is_some() {
        return router.layer(axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {
            let method = req.method().clone();
            let path = req.uri().path().to_owned();
            let response = next.run(req).await;
            eprintln!("dm-local {method} {path} {}", response.status());
            response
        }));
    }
    router
}