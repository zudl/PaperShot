use std::path::PathBuf;

use askama::Template;
use axum::body::Body;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::get;
use axum::{Router, middleware};
use tower_http::services::ServeFile;

use crate::app::App;
use crate::auth;
use crate::error::{Error, NOT_FOUND, Result};
use crate::pages::{html, message};
use crate::store::Media;
use crate::telemetry;

pub fn router(app: &App) -> Router<App> {
    Router::new()
        .route("/f/{id}", get(file))
        .route("/f/{id}/poster", get(poster))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::links))
        .route("/m/{id}", get(viewer))
}

#[derive(Template)]
#[template(path = "viewer.html")]
struct Viewer<'a> {
    name: &'a str,
    base: &'a str,
    media: &'a Media,
    video: bool,
    /// Its type.
    poster: Option<&'static str>,
    own: bool,
}

/// The same answer for unknown, unfinished, expired and deleted items and for every other path.
pub async fn missing(State(app): State<App>) -> Response {
    message(
        &app,
        StatusCode::NOT_FOUND,
        "Media unavailable",
        "The link has expired, was deleted, or never existed.",
        ("Open Library", "/library"),
    )
}

async fn find<T: Send + 'static>(
    app: &App,
    look: impl FnOnce(&App) -> Result<T> + Send + 'static,
) -> Result<T, Response> {
    match app.run(look).await {
        Ok(found) => Ok(found),
        Err(error) => {
            if let Error::Internal(reason, details) = error {
                telemetry::error(reason, details);
            }
            Err(missing(State(app.clone())).await)
        }
    }
}

async fn viewer(
    State(app): State<App>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response> {
    let visitor = auth::session(&app, &headers).await?;
    if app.config.auth.links_need_sign_in && visitor.is_none() {
        return Ok(auth::to_login(&uri));
    }
    let look = move |app: &App| {
        let (media, _) = app.published(&id)?;
        Ok((app.poster(&media).map(|(_, kind)| kind), media))
    };
    let (poster, media) = match find(&app, look).await {
        Ok(found) => found,
        Err(missing) => return Ok(missing),
    };
    let page = Viewer {
        name: &app.config.name,
        base: app.config.link_base(&headers),
        video: media.content_type == "video/mp4",
        poster,
        own: visitor.is_some_and(|account| account.id == media.account_id),
        media: &media,
    };
    Ok(html(StatusCode::OK, &page))
}

async fn file(
    State(app): State<App>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Result<Response> {
    let (media, path) = match find(&app, move |app| app.published(&id)).await {
        Ok(found) => found,
        Err(missing) => return Ok(missing),
    };
    let download = query.is_some_and(|query| query == "download");
    let name = disposition(download, &media.file_name);
    serve(path, request, &media.content_type, &name).await
}

async fn poster(
    State(app): State<App>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response> {
    let look = move |app: &App| app.poster(&app.published(&id)?.0).ok_or(NOT_FOUND);
    match find(&app, look).await {
        Ok((path, kind)) => serve(path, request, kind, "inline").await,
        Err(missing) => Ok(missing),
    }
}

pub async fn serve(path: PathBuf, request: Request, kind: &str, name: &str) -> Result<Response> {
    let response = ServeFile::new(path).try_call(request).await?;
    let mut response = response.map(Body::new);
    let ascii = "names are written in ASCII";
    let kind = HeaderValue::from_str(kind).expect(ascii);
    let name = HeaderValue::from_str(name).expect(ascii);
    for (header, value) in [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_DISPOSITION, name),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        ),
    ] {
        response.headers_mut().insert(header, value);
    }
    Ok(response)
}

pub fn disposition(download: bool, name: &str) -> String {
    let kind = if download { "attachment" } else { "inline" };
    let mut ascii = String::new();
    let mut encoded = String::new();
    for c in name.chars() {
        let c = if c.is_control() || matches!(c, '/' | '\\') {
            '_'
        } else {
            c
        };
        let plain = matches!(c, ' '..='~') && !matches!(c, '"' | '%');
        ascii.push(if plain { c } else { '_' });
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
            encoded.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}
