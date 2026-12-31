use std::fmt;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::devices::DeviceAccount;
use crate::error::{NOT_FOUND, Result};
use crate::public::{disposition, serve};
use crate::space::Space;
use crate::store::Media;

const PAGE: usize = 200;

pub fn router() -> Router<App> {
    Router::new()
        .route("/api/1/media", get(list))
        .route("/api/1/media/{id}/thumb", get(thumb))
        .route("/api/1/media/{id}/content", get(content))
}

/// The place of a page: after this item. For the apps a string without a meaning.
#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct Cursor {
    created_at: i64,
    public_id: String,
}

impl TryFrom<String> for Cursor {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        let parts = text.split_once('-').filter(|_| text.chars().all(plain));
        parts
            .and_then(|(created_at, public_id)| {
                Some(Self {
                    created_at: created_at.parse().ok()?,
                    public_id: public_id.into(),
                })
            })
            .ok_or("Not a place in the list")
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}-{}", self.created_at, self.public_id)
    }
}

#[derive(Deserialize)]
struct Place {
    before: Option<Cursor>,
    limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LibraryDto {
    server_now: i64,
    items: Vec<ItemDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<Space>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemDto {
    public_id: String,
    url: String,
    file_name: String,
    content_type: String,
    size_bytes: u64,
    sha256: String,
    created_at: i64,
    expires_at: i64,
}

/// Published and unexpired, newest first, and the place of the next page.
pub fn page(
    db: &Connection,
    account: i64,
    before: Option<&Cursor>,
    limit: usize,
    now: i64,
) -> Result<(Vec<Media>, Option<Cursor>)> {
    let (created_at, public_id) =
        before.map_or((i64::MAX, ""), |last| (last.created_at, &last.public_id));
    let mut items = db
        .prepare_cached(
            "SELECT * FROM media
             WHERE account_id = ? AND (created_at, public_id) < (?, ?) AND uploaded_at IS NOT NULL AND expires_at > ?
             ORDER BY created_at DESC, public_id DESC LIMIT ?",
        )?
        .query_map(
            params![account, created_at, public_id, now, limit as i64 + 1],
            Media::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next = items.last().filter(|_| more).map(|last| Cursor {
        created_at: last.created_at,
        public_id: last.public_id.clone(),
    });
    Ok((items, next))
}

async fn list(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Query(place): Query<Place>,
    headers: HeaderMap,
) -> Result<impl IntoResponse> {
    let limit = place.limit.unwrap_or(PAGE).clamp(1, PAGE);
    let base = app.config.link_base(&headers).to_owned();
    let answer = app
        .run(move |app| {
            let now = app.now();
            let (items, next, space) = {
                let db = app.conn();
                let (items, next) = page(&db, account.id, place.before.as_ref(), limit, now)?;
                let first = place.before.is_none();
                let space = first
                    .then(|| Space::of(&db, account.id, app.config.space_limit, now))
                    .transpose()?;
                (items, next, space)
            };
            // The app may erase its own copy of what is listed here.
            let whole = |media: &Media| app.whole_file(media).is_ok();
            let items = items.into_iter().filter(whole).map(|media| ItemDto {
                url: format!("{base}/m/{}", media.public_id),
                public_id: media.public_id,
                file_name: media.file_name,
                content_type: media.content_type,
                size_bytes: media.size_bytes,
                sha256: media.sha256.expect("the schema: a published row has it"),
                created_at: media.created_at,
                expires_at: media.expires_at,
            });
            Ok(LibraryDto {
                server_now: now,
                items: items.collect(),
                next: next.map(|next| next.to_string()),
                space,
            })
        })
        .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(answer)))
}

async fn thumb(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response> {
    let wanted = id.clone();
    let made = app.run(move |app| app.thumb(account.id, &wanted)).await?;
    let path = match made {
        Some(path) => path,
        None => {
            // In this order: only a published item gets here, and its lock is never held for long.
            let turn = app.thumbs.clone().lock_owned().await;
            let lock = app.locks.lock(&id).await;
            app.run(move |app| {
                let _turn = turn;
                app.make_thumb(lock, account.id, &id)
            })
            .await?
            .ok_or(NOT_FOUND)?
        }
    };
    serve(path, request, "image/jpeg", "inline").await
}

async fn content(
    State(app): State<App>,
    DeviceAccount(account): DeviceAccount,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response> {
    let (media, path) = app
        .run(move |app| app.own_published(account.id, &id))
        .await?;
    let name = disposition(true, &media.file_name);
    serve(path, request, &media.content_type, &name).await
}
