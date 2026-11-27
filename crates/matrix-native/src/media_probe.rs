use axum::{body::Body, extract::Request, response::Response};
use futures_util::StreamExt;
use aws_sdk_s3::{Client, primitives::ByteStream, types::{CompletedMultipartUpload, CompletedPart}};
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;
// Disposable diagnostic only. Drop cleanup is best effort; S3 lifecycle is the
// durable fallback if the execution environment is killed before cleanup runs.
struct AbortOnDrop { client: Client, bucket: String, key: String, id: String, armed: bool }
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if !self.armed {return}
        let (client,bucket,key,id)=(self.client.clone(),self.bucket.clone(),self.key.clone(),self.id.clone());
        if let Ok(runtime)=tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {let _=client.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await;});
        }
    }
}
static CLIENT: OnceCell<Client> = OnceCell::const_new();
static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
pub(crate) const LIMIT: usize = 50*1024*1024;
pub(crate) async fn client() -> &'static Client {
    CLIENT.get_or_init(|| async {
        let sdk = crate::shared_aws_config().await;
        #[cfg(debug_assertions)]
        if std::env::var_os("MATRIX_LOCAL_S3_PATH_STYLE").is_some() {
            return Client::from_conf(aws_sdk_s3::config::Builder::from(sdk).force_path_style(true).build());
        }
        Client::new(sdk)
    }).await
}
pub async fn upload(request: Request) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, &'static str)> {
    use axum::http::StatusCode;
    let bucket=std::env::var("G0_MEDIA_BUCKET").map_err(|_| (StatusCode::SERVICE_UNAVAILABLE,"not configured"))?;
    let key=format!("probe/{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|(StatusCode::SERVICE_UNAVAILABLE,"clock unavailable"))?.as_nanos());
    store(request,&bucket,&key).await.map(axum::Json).map_err(|status|(status,"S3 probe upload failed"))
}
pub(crate) async fn store(request: Request, bucket: &str, key: &str) -> Result<serde_json::Value,axum::http::StatusCode> {
    use axum::http::StatusCode;
    let _permit=UPLOADS.try_acquire().map_err(|_|StatusCode::TOO_MANY_REQUESTS)?;
    upload_inner(request,bucket.to_owned(),key.to_owned()).await.map_err(|error| if error.to_string()=="size limit" {StatusCode::PAYLOAD_TOO_LARGE}else{StatusCode::BAD_GATEWAY})
}
async fn upload_inner(request: Request, bucket: String, key: String) -> Result<serde_json::Value, Box<dyn std::error::Error+Send+Sync>> {
    let client=client().await;
    let created=client.create_multipart_upload().bucket(&bucket).key(&key).send().await?;
    let id=created.upload_id().ok_or("missing upload id")?;
    let mut cleanup=AbortOnDrop {client:client.clone(),bucket:bucket.clone(),key:key.clone(),id:id.to_owned(),armed:true};
    let result=async {
        let mut stream=request.into_body().into_data_stream();
        let mut buffer=Vec::with_capacity(5*1024*1024);
        let mut parts=Vec::new();let mut total=0usize;let mut hash=Sha256::new();
        while let Some(chunk)=stream.next().await {
            let chunk=chunk?;total+=chunk.len();if total>LIMIT {return Err("size limit".into())}
            hash.update(&chunk);
            let mut remaining=&chunk[..];
            while !remaining.is_empty() {
                let count=remaining.len().min(5*1024*1024-buffer.len());
                buffer.extend_from_slice(&remaining[..count]);remaining=&remaining[count..];
                if buffer.len()==5*1024*1024 {
                    let number=parts.len() as i32+1;
                    let result=client.upload_part().bucket(&bucket).key(&key).upload_id(id).part_number(number).body(ByteStream::from(std::mem::replace(&mut buffer,Vec::with_capacity(5*1024*1024)))).send().await?;
                    parts.push(CompletedPart::builder().part_number(number).e_tag(result.e_tag().ok_or("missing ETag")?).build());
                }
            }
        }
        if !buffer.is_empty() || parts.is_empty() {
            let number=parts.len() as i32+1;
            let result=client.upload_part().bucket(&bucket).key(&key).upload_id(id).part_number(number).body(ByteStream::from(buffer)).send().await?;
            parts.push(CompletedPart::builder().part_number(number).e_tag(result.e_tag().ok_or("missing ETag")?).build());
        }
        let part_count=parts.len();
        client.complete_multipart_upload().bucket(&bucket).key(&key).upload_id(id).multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build()).send().await?;
        Ok::<_,Box<dyn std::error::Error+Send+Sync>>(serde_json::json!({"bytes":total,"sha256":format!("{:x}",hash.finalize()),"key":key,"parts":part_count,"limit":LIMIT}))
    }.await;
    if result.is_err(){let _=client.abort_multipart_upload().bucket(&bucket).key(&key).upload_id(id).send().await;}
    cleanup.armed=false;
    result
}
pub async fn download(axum::extract::Query(query):axum::extract::Query<std::collections::HashMap<String,String>>) -> Result<Response,(axum::http::StatusCode,&'static str)> {
    let bucket=std::env::var("G0_MEDIA_BUCKET").map_err(|_|(axum::http::StatusCode::SERVICE_UNAVAILABLE,"not configured"))?;
    let key=query.get("key").filter(|key|key.starts_with("probe/")).ok_or((axum::http::StatusCode::BAD_REQUEST,"invalid key"))?;
    let object=client().await.get_object().bucket(bucket).key(key).send().await.map_err(|_|(axum::http::StatusCode::BAD_GATEWAY,"S3 read failed"))?;
    Ok(object_response(object))
}
pub(crate) fn object_response(object: aws_sdk_s3::operation::get_object::GetObjectOutput) -> Response {
    let content_length = object.content_length();
    let stream=futures_util::stream::try_unfold(object.body,|mut body|async move {match body.next().await {Some(chunk)=>chunk.map(|bytes|Some((bytes,body))),None=>Ok(None)}});
    let mut response=Response::new(Body::from_stream(stream));
    response.headers_mut().insert("content-type", "application/octet-stream".parse().unwrap());
    response.headers_mut().insert("x-content-type-options", "nosniff".parse().unwrap());
    if let Some(length) = content_length {
        if let Ok(value) = length.to_string().parse() { response.headers_mut().insert("content-length",value); }
    }
    response
}
