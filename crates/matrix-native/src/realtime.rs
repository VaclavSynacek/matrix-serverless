use aws_credential_types::provider::ProvideCredentials;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::{connect_async_with_config, tungstenite::{client::IntoClientRequest, Message, protocol::WebSocketConfig}};
use std::{error::Error, time::{Duration, SystemTime}};
pub(crate) fn event_position(event: &Value) -> Option<String> {
    if let Some(events)=event.as_array() { return events.iter().find_map(event_position); }
    if let Some(text)=event.as_str() {
        let parsed: Value=serde_json::from_str(text).ok()?;
        if parsed.is_string() { return None; }
        return event_position(&parsed);
    }
    if event["kind"] != "sync.changed" { return None; }
    event["position"].as_str().filter(|position|position.len()<=128).map(str::to_owned)
}

fn matches_subscription(value: &Value) -> bool { value["id"] == "matrix" }

pub static RESET: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub static EVENTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static POSITION: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
pub static FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

async fn authorization(config: &aws_config::SdkConfig, host: &str, body: &str) -> Result<Value> {
    use aws_sigv4::http_request::{SignableRequest, SignableBody, SigningSettings, sign};
    let credentials = config.credentials_provider().ok_or("missing credential provider")?.provide_credentials().await?;
    let identity = credentials.into();
    let params = aws_sigv4::sign::v4::SigningParams::builder().identity(&identity)
        .region(config.region().ok_or("missing region")?.as_ref()).name("appsync")
        .time(SystemTime::now()).settings(SigningSettings::default()).build()?.into();
    let url = format!("https://{host}/event");
    let headers = [("accept", "application/json, text/javascript"), ("content-encoding", "amz-1.0"), ("content-type", "application/json; charset=UTF-8"), ("host", host)];
    let request = SignableRequest::new("POST", &url, headers.into_iter(), SignableBody::Bytes(body.as_bytes()))?;
    let (instructions, _) = sign(request, &params)?.into_parts();
    let mut auth = serde_json::Map::new();
    for (k,v) in headers { auth.insert(k.into(), v.into()); }
    for (name, value) in instructions.headers() { auth.insert(name.into(), value.into()); }
    Ok(Value::Object(auth))
}

pub fn start() -> watch::Sender<u64> {
    let (tx, _) = watch::channel(0u64);
    let output = tx.clone();
    tokio::spawn(async move {
        let config = crate::shared_aws_config().await;
        let Ok(host) = std::env::var("APPSYNC_HTTP_HOST") else { return };
        let Ok(realtime) = std::env::var("APPSYNC_REALTIME_HOST") else { return };
        let mut failures = 0u32;
        loop {
            let outcome = tokio::select! {
                result=connection(&config, &host, &realtime, &tx)=>result,
                _=RESET.notified()=>Err("diagnostic reconnect".into()),
            };
            if outcome.is_err() { FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
            if READY.swap(false, std::sync::atomic::Ordering::Relaxed) {
                tx.send_modify(|v| *v = v.wrapping_add(1));
            }
            eprintln!("AppSync connection ended; retry scheduled");
            failures = (failures + 1).min(6);
            let jitter = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().subsec_millis() as u64;
            tokio::time::sleep(Duration::from_millis((500u64 << failures) + jitter)).await;
        }
    });
    output
}

async fn connection(config: &aws_config::SdkConfig, host: &str, realtime: &str, tx: &watch::Sender<u64>) -> Result<()> {
    let auth = authorization(config, host, "{}").await?;
    let mut request = format!("wss://{realtime}/event/realtime").into_client_request()?;
    request.headers_mut().insert("sec-websocket-protocol", format!("aws-appsync-event-ws, header-{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&auth)?)).parse()?);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(15), connect_async_with_config(request, Some(WebSocketConfig::default().max_message_size(Some(65536)).max_frame_size(Some(65536)).write_buffer_size(8192).max_write_buffer_size(131072)), false)).await??;
    socket.send(Message::Text(json!({"type":"connection_init"}).to_string().into())).await?;
    let mut heartbeat = Duration::from_secs(15);
    let mut deadline = tokio::time::Instant::now() + heartbeat;
    let mut ready = false;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next()).await?.ok_or("socket closed")??;
        if let Message::Ping(bytes) = message { socket.send(Message::Pong(bytes)).await?; continue; }
        if let Message::Close(_) = message { return Err("remote close".into()); }
        let Message::Text(text) = message else { continue };
        let value: Value = serde_json::from_str(&text)?;
        match value["type"].as_str().unwrap_or("") {
            "connection_ack" => {
                heartbeat = Duration::from_millis(value["connectionTimeoutMs"].as_u64().unwrap_or(300000).clamp(1000, 300000));
                deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                let auth = authorization(config, host, "{\"channel\":\"/matrix/changes\"}").await?;
                socket.send(Message::Text(json!({"type":"subscribe", "id":"matrix", "channel":"/matrix/changes", "authorization":auth}).to_string().into())).await?;
            }
            "ka" if ready => deadline = tokio::time::Instant::now() + heartbeat,
            "subscribe_success" if matches_subscription(&value) => {
                ready = true;
                READY.store(true, std::sync::atomic::Ordering::Relaxed);
                deadline = tokio::time::Instant::now() + heartbeat;
                tx.send_modify(|v| *v = v.wrapping_add(1));
            }
            "data" if ready && matches_subscription(&value) => {
                if let Some(position) = event_position(&value["event"]) {
                    *POSITION.lock().unwrap() = position;
                }
                EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tx.send_modify(|v| *v = v.wrapping_add(1));
            }
            "subscribe_error" | "connection_error" | "broadcast_error" => return Err("AppSync rejected operation".into()),
            _ => {}
        }
    }
}
