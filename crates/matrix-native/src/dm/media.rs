//! Local authenticated Matrix media. It never receives client attachment keys.
use super::*;
use axum::extract::Request;
use crate::media_probe::{client, object_response, store, LIMIT};

fn bucket() -> Result<String> { std::env::var("MATRIX_DM_MEDIA_BUCKET").map_err(|_|unavailable()) }
fn valid_id(id: &str) -> bool { id.len()==43 && id.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-' || b==b'_') }
fn too_large() -> Error { Error(StatusCode::PAYLOAD_TOO_LARGE,"M_TOO_LARGE","Attachment exceeds the upload limit") }
fn missing() -> Error { Error(StatusCode::NOT_FOUND,"M_NOT_FOUND","Media not found") }

async fn config(State(app): State<Arc<App>>,headers: HeaderMap) -> Result<Json<Value>> {
    app.auth(&headers).await?;
    bucket()?;
    Ok(Json(json!({"m.upload.size":LIMIT})))
}

async fn upload(State(app): State<Arc<App>>,request: Request) -> Result<Json<Value>> {
    app.auth(request.headers()).await?;
    let bucket = bucket()?;
    if request.headers().get("content-length").and_then(|n|n.to_str().ok()).and_then(|n|n.parse::<u64>().ok()).is_some_and(|n|n>LIMIT as u64) {
        return Err(too_large());
    }
    let id = random()?;
    let object = format!("matrix-media/{id}");
    store(request,&bucket,&object).await.map_err(|status|match status {
        StatusCode::PAYLOAD_TOO_LARGE => too_large(),
        StatusCode::TOO_MANY_REQUESTS => Error(status,"M_LIMIT_EXCEEDED","Upload capacity reached"),
        _ => unavailable(),
    })?;
    Ok(Json(json!({"content_uri":format!("mxc://{}/{id}",app.server)})))
}

async fn serve(app: &App,headers: &HeaderMap,server: &str,id: &str) -> Result<Response> {
    app.auth(headers).await?;
    // Matrix authenticated-media semantics: possession of an opaque MXC ID
    // and a local token permit download. This is not a room ACL. The sender
    // shares the attachment decryption key separately via room encryption.
    if server!=app.server || !valid_id(id) { return Err(missing()); }
    let object = client().await.get_object().bucket(bucket()?).key(format!("matrix-media/{id}")).send().await.map_err(|error|{
        if error.as_service_error().is_some_and(|e|e.is_no_such_key()) { missing() } else { unavailable() }
    })?;
    app.auth(headers).await?;
    let mut response = object_response(object);
    response.headers_mut().insert("cache-control",axum::http::HeaderValue::from_static("private, no-store"));
    response.headers_mut().insert("content-disposition",axum::http::HeaderValue::from_static("attachment"));
    Ok(response)
}
async fn download(State(app): State<Arc<App>>,headers: HeaderMap,Path((server,id)): Path<(String,String)>) -> Result<Response> {
    serve(&app,&headers,&server,&id).await
}
async fn download_named(State(app): State<Arc<App>>,headers: HeaderMap,Path((server,id,_name)): Path<(String,String,String)>) -> Result<Response> {
    serve(&app,&headers,&server,&id).await
}

async fn legacy_download(State(app): State<Arc<App>>,headers: HeaderMap,Path((server,id)): Path<(String,String)>) -> Result<Response> {
    // Some clients attach a Bearer token even on the old path. Treat the
    // path as an authenticated alias, never as access to public media.
    if !headers.contains_key(axum::http::header::AUTHORIZATION) { return Err(missing()); }
    serve(&app,&headers,&server,&id).await
}
async fn legacy_download_named(State(app): State<Arc<App>>,headers: HeaderMap,Path((server,id,_name)): Path<(String,String,String)>) -> Result<Response> {
    legacy_download(State(app),headers,Path((server,id))).await
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/_matrix/media/v3/upload",axum::routing::post(upload))
        .route("/_matrix/media/v3/config",get(config))
        .route("/_matrix/media/v3/download/{server}/{id}",get(legacy_download))
        .route("/_matrix/media/v3/download/{server}/{id}/{filename}",get(legacy_download_named))
        .route("/_matrix/client/v1/media/config",get(config))
        .route("/_matrix/client/v1/media/download/{server}/{id}",get(download))
        .route("/_matrix/client/v1/media/download/{server}/{id}/{filename}",get(download_named))
}
