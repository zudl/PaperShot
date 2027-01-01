use std::fmt;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::devices::DeviceAccount;
use crate::error::{Code, Error, NOT_FOUND, Result};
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

#[derive(Clone, Copy)]
pub enum Order {
    /// Of the apps: a later upload never lands behind a place they have read.
    Uploaded,
    Captured,
    Updated,
    Largest,
}

impl Order {
    /// The letter of its places, which keeps one of another order out; the columns, highest first. The id after them
    /// makes the order strict.
    fn parts(self) -> (&'static str, &'static str, Option<&'static str>) {
        match self {
            Self::Uploaded => ("", "created_at", None),
            Self::Captured => ("", "captured_at", None),
            Self::Updated => ("u", "uploaded_at", None),
            Self::Largest => ("s", "size_bytes", Some("captured_at")),
        }
    }

    pub fn rank(self, media: &Media) -> Rank {
        match self {
            Self::Uploaded => Rank(media.created_at, None),
            Self::Captured => Rank(media.captured_at, None),
            Self::Updated => Rank(media.uploaded_at.unwrap_or_default(), None),
            Self::Largest => Rank(media.size_bytes as i64, Some(media.captured_at)),
        }
    }
}

/// Of the columns of an order.
#[derive(Clone, Copy)]
pub struct Rank(i64, Option<i64>);

impl fmt::Display for Rank {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)?;
        self.1.map_or(Ok(()), |second| write!(f, "-{second}"))
    }
}

/// The place of a page: after this item. For the apps a string without a meaning.
#[derive(Clone)]
pub struct Cursor {
    order: Order,
    rank: Rank,
    public_id: String,
}

impl Cursor {
    pub fn read(order: Order, text: &str) -> Option<Self> {
        let (letter, _, second) = order.parts();
        let (first, mut rest) = text.strip_prefix(letter)?.split_once('-')?;
        let mut rank = Rank(first.parse().ok()?, None);
        if second.is_some() {
            let (second, after) = rest.split_once('-')?;
            rank.1 = Some(second.parse().ok()?);
            rest = after;
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        rest.chars().all(plain).then(|| Self {
            order,
            rank,
            public_id: rest.into(),
        })
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}{}-{}",
            self.order.parts().0,
            self.rank,
            self.public_id
        )
    }
}

#[derive(Deserialize)]
struct Place {
    before: Option<String>,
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
    captured_at: i64,
    updated_at: i64,
    expires_at: i64,
}

/// Published and unexpired, of one content type or all, and the place of the next page.
pub fn page(
    db: &Connection,
    account: i64,
    only: Option<&str>,
    order: Order,
    before: Option<&Cursor>,
    limit: usize,
    now: i64,
) -> Result<(Vec<Media>, Option<Cursor>)> {
    let (_, first, second) = order.parts();
    let (columns, by) = match second {
        Some(second) => (
            format!("{first}, {second}"),
            format!("{first} DESC, {second}"),
        ),
        None => (first.to_owned(), first.to_owned()),
    };
    let mut values: Vec<Value> = vec![account.into(), now.into()];
    let mut more = String::new();
    if let Some(only) = only {
        more += " AND content_type = ?";
        values.push(only.to_owned().into());
    }
    if let Some(last) = before {
        let marks = if second.is_some() { "?, ?, ?" } else { "?, ?" };
        more += &format!(" AND ({columns}, public_id) < ({marks})");
        values.push(last.rank.0.into());
        values.extend(last.rank.1.map(Value::from));
        values.push(last.public_id.clone().into());
    }
    values.push((limit as i64 + 1).into());
    let mut items = db
        .prepare_cached(&format!(
            "SELECT * FROM media
             WHERE account_id = ? AND uploaded_at IS NOT NULL AND expires_at > ?{more}
             ORDER BY {by} DESC, public_id DESC LIMIT ?"
        ))?
        .query_map(params_from_iter(values), Media::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let full = items.len() > limit;
    items.truncate(limit);
    let next = items.last().filter(|_| full).map(|last| Cursor {
        order,
        rank: order.rank(last),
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
    let read = |text: &String| {
        let wrong = Error::Refused(Code::InvalidRequest, "Not a place in the list");
        Cursor::read(Order::Uploaded, text).ok_or(wrong)
    };
    let before = place.before.as_ref().map(read).transpose()?;
    let answer = app
        .run(move |app| {
            let now = app.now();
            let (items, next, space) = {
                let db = app.conn();
                let (items, next) = page(
                    &db,
                    account.id,
                    None,
                    Order::Uploaded,
                    before.as_ref(),
                    limit,
                    now,
                )?;
                let first = before.is_none();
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
                captured_at: media.captured_at,
                updated_at: media
                    .uploaded_at
                    .expect("the schema: a published row has it"),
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
