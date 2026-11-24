use axum::{Router, routing::{get, any}, extract::Request, response::Response};
use napi_derive::napi;
mod realtime;
mod media_probe;
mod dm;
#[cfg(test)]
mod realtime_tests;
use std::sync::{OnceLock, atomic::{AtomicBool, Ordering}};
use tokio::sync::watch;

#[napi_derive::module_init]
fn initialize_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .expect("create bounded native runtime");
    napi::bindgen_prelude::create_custom_tokio_runtime(runtime);
}

static AWS_CONFIG: tokio::sync::OnceCell<aws_config::SdkConfig> = tokio::sync::OnceCell::const_new();
pub(crate) async fn shared_aws_config() -> &'static aws_config::SdkConfig {
    AWS_CONFIG.get_or_init(|| aws_config::load_defaults(aws_config::BehaviorVersion::latest())).await
}

async fn credentials_probe() -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, &'static str)> {
    use aws_credential_types::provider::ProvideCredentials;
    use sha2::{Digest, Sha256};
    let config=shared_aws_config().await;
    let provider=config.credentials_provider().ok_or((axum::http::StatusCode::SERVICE_UNAVAILABLE,"credential provider unavailable"))?;
    let credentials=provider.provide_credentials().await.map_err(|_|(axum::http::StatusCode::SERVICE_UNAVAILABLE,"credentials unavailable"))?;
    let fingerprint=format!("{:x}",Sha256::digest(credentials.access_key_id().as_bytes()));
    Ok(axum::Json(serde_json::json!({
        "fingerprint":&fingerprint[..16],
        "expiry_unix":credentials.expiry().and_then(|expiry|expiry.duration_since(std::time::UNIX_EPOCH).ok()).map(|duration|duration.as_secs()),
        "environment":std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim()
    })))
}

static STARTED: AtomicBool = AtomicBool::new(false);
static STOP: OnceLock<watch::Sender<bool>> = OnceLock::new();

#[napi]
pub async fn start(endpoint: String) -> napi::Result<()> {
    if STARTED.swap(true, Ordering::SeqCst) {
        return Err(napi::Error::from_reason("server already started"));
    }
    let (tx, mut rx) = watch::channel(false);
    STOP.set(tx).map_err(|_| napi::Error::from_reason("shutdown already initialized"))?;
    let listener = tokio::net::TcpListener::bind(&endpoint).await
        .map_err(|e| napi::Error::from_reason(format!("bind failed: {e}")))?;
    let live = Router::new().route("/health/live", get(|| async { "native-rust-listener" }));
    let app = if let Ok(table) = std::env::var("MATRIX_DM_TABLE") {
        let server = std::env::var("MATRIX_DM_SERVER").map_err(|_| napi::Error::from_reason("DM server name missing"))?;
        live.merge(dm::router(table, server))
    } else {
        let notifications = realtime::start();
        live
        .route("/probe/credentials", get(credentials_probe))
        .route("/probe/reconnect", axum::routing::post(|| async { realtime::RESET.notify_one(); "reconnect requested" }))
        .route("/probe/s3", axum::routing::post(media_probe::upload).get(media_probe::download))
        .route("/probe/ready", get(|| async { if realtime::READY.load(Ordering::Relaxed) { "ready" } else { "disconnected" } }))
        .route("/probe/environment", get(|| async { std::env::var("AWS_LAMBDA_LOG_STREAM_NAME").unwrap_or_else(|_| std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default()) }))
        .route("/probe/watch", get(move || { let mut rx = notifications.subscribe(); async move {
            rx.borrow_and_update();
            let woke = tokio::time::timeout(std::time::Duration::from_secs(60), rx.changed()).await.is_ok();
            axum::Json(serde_json::json!({
                "woke":woke,
                "environment":std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim(),
                "ready":realtime::READY.load(Ordering::Relaxed),
                "events":realtime::EVENTS.load(Ordering::Relaxed),
                "position":realtime::POSITION.lock().unwrap().clone()
            }))
        }}))
        .route("/probe/echo/{*target}", any(echo))
        .route("/probe/resources", get(|| async {
            std::fs::read_to_string("/proc/self/status").unwrap_or_default()
        }))
        .route("/probe/hold", get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            "held-by-rust"
        }))
    };
    axum::serve(listener, app).with_graceful_shutdown(async move {
        if !*rx.borrow_and_update() { let _ = rx.changed().await; }
    }).await.map_err(|e| napi::Error::from_reason(format!("serve failed: {e}")))
}

// Disposable G0 diagnostic only: echoes caller-supplied headers, never logs them.
async fn echo(request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert("x-probe-method", parts.method.as_str().parse().unwrap());
    if let Ok(target) = parts.uri.to_string().parse() {
        headers.insert("x-probe-target", target);
    }
    if let Some(value) = parts.headers.get("authorization") {
        headers.insert("x-probe-authorization", value.clone());
    }
    response
}

#[napi]
pub fn stop() {
    if let Some(tx) = STOP.get() { let _ = tx.send(true); }
}
