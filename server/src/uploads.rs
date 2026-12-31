use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::app::{App, link_id};
use crate::devices::DeviceAccount;
use crate::error::{Code, Error, NOT_FOUND, Result, refuse};
use crate::store::{CHUNK_BYTES, Media, NewUpload, POSTER_BYTES, Part};
use crate::telemetry::Upload;

pub const JSON_LIMIT: usize = 64 * 1024;
/// A silent client must not hold the lock of its item for ever.
const CHUNK_IDLE: Duration = Duration::from_secs(30);
const WRITE_BYTES: usize = 128 * 1024;

pub fn router() -> Router<App> {
    let poster = put(poster).layer(DefaultBodyLimit::max(POSTER_BYTES));
    Router::new()
        .route("/api/server", get(server))
        .route("/api/1/media", post(create))
        .route("/api/1/media/{id}", get(state).delete(delete))
        .route("/api/1/media/{id}/content", put(append))
        .route("/api/1/media/{id}/poster", poster)
        .route("/api/1/media/{id}/complete", post(complete))
}

pub struct JsonBody<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = Error;

    async fn from_request(request: Request, state: &S) -> Result<Self> {
        Ok(Self(Json::from_request(request, state).await?.0))
    }
}

/// The numbers in the paths that are served. The path that tells them has none: an app of any age can ask.
#[derive(Serialize)]
struct Api {
    min: u32,
    max: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerDto {
    key: String,
    /// Only for a connected device: whoever blocks the server must not learn what is left.
    #[serde(skip_serializing_if = "Option::is_none")]
    addresses: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proof: Option<String>,
    api: Api,
    name: String,
    max_file_bytes: u64,
    max_expiry_days: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreatedDto {
    public_id: String,
    chunk_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct Offset {
    offset: u64,
}

#[derive(Deserialize)]
struct CompleteDto {
    sha256: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublishedDto {
    url: String,
    expires_at: i64,
}

/// What the application asks to be proved.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Asked {
    address: String,
    nonce: String,
}

async fn server(
    State(app): State<App>,
    device: Result<DeviceAccount>,
    Query(asked): Query<Asked>,
) -> impl IntoResponse {
    let (config, known) = (&app.config, device.is_ok());
    let answer = ServerDto {
        key: app.key.public(),
        addresses: known.then(|| config.addresses.clone()),
        proof: (app.key).proof(config, &asked.address, &asked.nonce, known),
        api: Api { min: 1, max: 1 },
        name: config.name.clone(),
        max_file_bytes: config.max_file_bytes,
        max_expiry_days: config.max_expiry_days,
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(answer))
}

async fn create(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    JsonBody(new): JsonBody<NewUpload>,
) -> Result<Json<CreatedDto>> {
    let public_id = app
        .run(move |app| app.create_upload(account.id, &new, link_id))
        .await?;
    Ok(Json(CreatedDto {
        public_id,
        chunk_bytes: CHUNK_BYTES,
    }))
}

async fn state(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
) -> Result<Json<Offset>> {
    let lock = app.locks.lock(&id).await;
    let offset = app
        .run(move |app| app.upload_offset(lock, account.id, &id))
        .await?;
    Ok(Json(Offset { offset }))
}

async fn append(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
    Query(query): Query<Offset>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Offset>> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    if length.is_some_and(|length| length > CHUNK_BYTES) {
        return refuse(Code::TooLarge, "Chunk is too large");
    }
    let lock = app.locks.lock(&id).await;
    let part = app
        .run(move |app| app.open_part(lock, account.id, &id, query.offset))
        .await;
    match part {
        Ok(part) => receive(&app, part, body).await.map(Json),
        Err(error) => Err(refused(body, error).await),
    }
}

/// Reads the rest of the chunk: a close with unread bytes resets the connection, and the client
/// loses the answer.
async fn refused(mut body: Body, error: Error) -> Error {
    let mut left = CHUNK_BYTES;
    while left > 0
        && let Ok(Some(Ok(frame))) = timeout(CHUNK_IDLE, body.frame()).await
    {
        left = left.saturating_sub(frame.data_ref().map_or(0, |bytes| bytes.len() as u64));
    }
    error
}

/// Bytes received before a failure stay and count.
async fn receive(app: &App, mut part: Part, mut body: Body) -> Result<Offset> {
    let _running = Upload::begin();
    let mut buffer = Vec::with_capacity(2 * WRITE_BYTES);
    let mut received = Ok(());
    loop {
        let end = match timeout(CHUNK_IDLE, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(bytes) = frame.data_ref() {
                    buffer.extend_from_slice(bytes);
                }
                false
            }
            Ok(None) => true,
            Ok(Some(Err(_))) => {
                received = refuse(Code::InvalidRequest, "Connection lost");
                true
            }
            Err(_) => {
                received = refuse(Code::TimedOut, "Upload stalled");
                true
            }
        };
        if buffer.len() >= WRITE_BYTES || end {
            let written = app.run(move |_| {
                part.write(&buffer)?;
                buffer.clear();
                Ok((part, buffer))
            });
            (part, buffer) = match written.await {
                Ok(next) => next,
                Err(error) if end => return Err(error),
                Err(error) => return Err(refused(body, error).await),
            };
        }
        if end {
            break;
        }
    }
    let offset = app.run(move |app| part.finish(app)).await?;
    received.map(|()| Offset { offset })
}

async fn poster(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode> {
    let poster = body.or_else(|error| match error.status() {
        StatusCode::PAYLOAD_TOO_LARGE => refuse(Code::TooLarge, "Poster is too large"),
        _ => refuse(Code::InvalidRequest, "Connection lost"),
    })?;
    let lock = app.locks.lock(&id).await;
    app.run(move |app| app.put_poster(lock, account.id, &id, &poster))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CompleteDto>,
) -> Result<Json<PublishedDto>> {
    let lock = app.locks.lock(&id).await;
    let media: Media = app
        .run(move |app| app.complete_upload(lock, account.id, &id, &body.sha256))
        .await?;
    Ok(Json(PublishedDto {
        url: format!("{}/m/{}", app.config.link_base(&headers), media.public_id),
        expires_at: media.expires_at,
    }))
}

async fn delete(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let lock = app.locks.lock(&id).await;
    let deleted = app
        .run(move |app| app.delete_media(lock, account.id, &id))
        .await?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(NOT_FOUND)
    }
}
