use std::sync::LazyLock;
use std::time::Duration;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router, middleware};
use chrono::DateTime;
use rusqlite::params;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::app::{App, DAY, hex, utc_date};
use crate::auth::{self, Account, Person};
use crate::client::{self, Download, System};
use crate::devices::{self, Device};
use crate::error::{Error, Result};
use crate::library::{self, Cursor, Order};
use crate::public;
use crate::space::Space;
use crate::store::Media;

const PAGE: usize = 60;
/// Days that a link can still get, from each change.
const LONGEST: i64 = 365;
/// Shorter than a proxy waits for an answer: nginx 60 s, Cloudflare 100 s.
const HOLD: Duration = Duration::from_secs(25);

pub fn router(app: &App) -> Router<App> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/library") }))
        .route("/library", get(media))
        .route("/library/changes", get(changes))
        .route("/library/delete", post(delete))
        .route("/library/{id}/expiry", post(set_expiry))
        .route("/devices", get(show_devices))
        .route("/devices/{id}/revoke", post(revoke))
        .route("/devices/sign-out", post(sign_out))
        .route("/connect", get(connect).post(confirm_connect))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            auth::same_origin,
        ))
        .route("/assets/{name}", get(serve_asset))
}

struct Asset {
    name: &'static str,
    kind: &'static str,
    body: String,
    hash: String,
}

impl Asset {
    fn new(name: &'static str, kind: &'static str, body: String) -> Self {
        let hash = hex(&Sha256::digest(&body)[..8]);
        Self {
            name,
            kind,
            body,
            hash,
        }
    }

    fn address(&self) -> String {
        format!("/assets/{}?v={}", self.name, self.hash)
    }
}

static ASSETS: LazyLock<[Asset; 4]> = LazyLock::new(|| {
    let icon = include_str!("../assets/icon.svg").to_owned();
    let icon = Asset::new("icon.svg", "image/svg+xml", icon);
    let css = include_str!("../assets/app.css").replace("/assets/icon.svg", &icon.address());
    let js = include_str!("../assets/app.js").to_owned();
    let theme = include_str!("../assets/theme.js").to_owned();
    [
        Asset::new("app.css", "text/css", css),
        Asset::new("app.js", "text/javascript", js),
        Asset::new("theme.js", "text/javascript", theme),
        icon,
    ]
});

/// The address of an asset for a template.
pub fn asset(name: &str) -> String {
    let asset = ASSETS.iter().find(|asset| asset.name == name);
    asset.expect("a template names an asset").address()
}

#[derive(Deserialize)]
struct Version {
    v: Option<String>,
}

async fn serve_asset(
    State(app): State<App>,
    Path(name): Path<String>,
    Query(version): Query<Version>,
) -> Response {
    let Some(asset) = ASSETS.iter().find(|asset| asset.name == name) else {
        return public::missing(State(app)).await;
    };
    let cache = match version.v {
        None => "no-cache",
        Some(hash) if hash == asset.hash => "public, max-age=31536000, immutable",
        // A page of another version: kept, this body would answer for that one after a rollback.
        Some(_) => "no-store",
    };
    let headers = [
        (header::CONTENT_TYPE, asset.kind),
        (header::CACHE_CONTROL, cache),
    ];
    (headers, asset.body.as_str()).into_response()
}

pub fn html(status: StatusCode, page: &impl Template) -> Response {
    html_posting_to(status, page, "")
}

// Browsers apply form-action to the redirect after a post too.
fn html_posting_to(status: StatusCode, page: &impl Template, target: &str) -> Response {
    let body = match page.render() {
        Ok(body) => body,
        Err(error) => {
            return Error::Internal("A page could not be drawn", format!("template: {error}"))
                .into_response();
        }
    };
    let policy = format!(
        "default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; \
         media-src 'self'; connect-src 'self'; form-action 'self' {target}; \
         frame-ancestors 'none'; base-uri 'none'"
    );
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).expect("the policy is ASCII"),
    );
    response
}

#[derive(Template)]
#[template(path = "message.html")]
struct Message<'a> {
    name: &'a str,
    title: &'a str,
    text: &'a str,
    href: &'a str,
    action: &'a str,
}

pub fn message(
    app: &App,
    status: StatusCode,
    title: &str,
    text: &str,
    (action, href): (&str, &str),
) -> Response {
    html(
        status,
        &Message {
            name: &app.config.name,
            title,
            text,
            href,
            action,
        },
    )
}

impl Media {
    fn lasts(&self, days: i64, now: &i64) -> bool {
        utc_date(self.expires_at) == utc_date(now + days * DAY)
    }

    fn soon(&self, now: &i64) -> bool {
        self.expires_at < now + 3 * DAY
    }
}

#[derive(Template)]
#[template(path = "media.html")]
struct MediaPage<'a> {
    name: &'a str,
    page: &'a str,
    email: &'a str,
    admin: bool,
    base_url: &'a str,
    version: String,
    query: String,
    paged: bool,
    /// Title, address, chosen; none in an empty library.
    filters: Vec<(&'static str, String, bool)>,
    orders: Vec<(&'static str, String, bool)>,
    order: Order,
    newest_first: String,
    /// Instead of the files.
    nothing: &'static str,
    /// With a poster or without.
    items: Vec<(Media, bool)>,
    older: Option<String>,
    now: i64,
    space: Space,
    choices: [(i64, String); 4],
    /// Without an app: only it uploads.
    newcomer: bool,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Only {
    Screenshots,
    Videos,
    Gifs,
}

/// Names and order as in the Library of the app.
const FILTERS: [(Option<Only>, &str); 4] = [
    (None, "All"),
    (Some(Only::Screenshots), "Screenshots"),
    (Some(Only::Videos), "Videos"),
    (Some(Only::Gifs), "GIFs"),
];

impl Only {
    fn value(self) -> &'static str {
        match self {
            Self::Screenshots => "screenshots",
            Self::Videos => "videos",
            Self::Gifs => "gifs",
        }
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Screenshots => "image/png",
            Self::Videos => "video/mp4",
            Self::Gifs => "image/gif",
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::Screenshots => "No screenshots",
            Self::Videos => "No videos",
            Self::Gifs => "No GIFs",
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Sort {
    Updated,
    Size,
}

const ORDERS: [(Option<Sort>, &str); 3] = [
    (None, "Newest first"),
    (Some(Sort::Updated), "Recently updated"),
    (Some(Sort::Size), "Largest first"),
];

impl MediaPage<'_> {
    /// Instead of the days, in an order that is not theirs.
    fn heading(&self) -> Option<&'static str> {
        let chosen = self.orders.iter().skip(1).find(|(_, _, chosen)| *chosen);
        chosen.map(|(title, _, _)| *title)
    }
}

/// The place in the list; the actions carry it and return to it.
#[derive(Deserialize)]
#[serde(from = "Asked")]
struct Place {
    only: Option<Only>,
    sort: Option<Sort>,
    before: Option<Cursor>,
}

#[derive(Deserialize)]
struct Asked {
    only: Option<Only>,
    sort: Option<Sort>,
    before: Option<String>,
}

impl From<Asked> for Place {
    /// A place of another order, or one that cannot be read, is the first page.
    fn from(Asked { only, sort, before }: Asked) -> Self {
        let mut place = Self {
            only,
            sort,
            before: None,
        };
        place.before = before.and_then(|text| Cursor::read(place.order(), &text));
        place
    }
}

impl Place {
    fn order(&self) -> Order {
        match self.sort {
            None => Order::Captured,
            Some(Sort::Updated) => Order::Updated,
            Some(Sort::Size) => Order::Largest,
        }
    }

    fn query(&self) -> String {
        let only = self.only.map(|only| format!("only={}", only.value()));
        let sort = self.sort.map(|sort| match sort {
            Sort::Updated => "sort=updated".to_owned(),
            Sort::Size => "sort=size".to_owned(),
        });
        let before = self
            .before
            .as_ref()
            .map(|before| format!("before={before}"));
        let parts: Vec<_> = only.into_iter().chain(sort).chain(before).collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("?{}", parts.join("&"))
        }
    }

    fn address(&self) -> String {
        format!("/library{}", self.query())
    }

    fn first(only: Option<Only>, sort: Option<Sort>) -> String {
        let before = None;
        Self { only, sort, before }.address()
    }

    fn back(&self) -> Redirect {
        Redirect::to(&self.address())
    }
}

async fn media(
    State(app): State<App>,
    Person(account): Person,
    headers: HeaderMap,
    Query(place): Query<Place>,
) -> Result<Response> {
    let (now, before) = (app.now(), place.before.clone());
    let only = place.only.map(Only::content_type);
    let order = place.order();
    let version = library_version(&app, &account);
    let limit = app.config.space_limit;
    let (space, any, (items, next)) = app
        .db(move |db| {
            let space = Space::of(db, account.id, limit, now)?;
            let any: bool = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM media
                 WHERE account_id = ? AND uploaded_at IS NOT NULL AND expires_at > ?)",
                [account.id, now],
                |row| row.get(0),
            )?;
            Ok((
                space,
                any,
                library::page(db, account.id, only, order, before.as_ref(), PAGE, now)?,
            ))
        })
        .await?;
    let newcomer =
        !any && place.before.is_none() && devices::list(&app, account.id, None).await?.is_empty();
    let nothing = match place.only {
        _ if place.before.is_some() => "No files here",
        Some(only) if any => only.nothing(),
        _ => "Nothing here yet",
    };
    let (mut filters, mut orders) = (vec![], vec![]);
    if any {
        filters = FILTERS
            .map(|(only, title)| (title, Place::first(only, place.sort), only == place.only))
            .into();
        orders = ORDERS
            .map(|(sort, title)| (title, Place::first(place.only, sort), sort == place.sort))
            .into();
    }
    let older = next.map(|next| {
        let older = Place {
            only: place.only,
            sort: place.sort,
            before: Some(next),
        };
        older.address()
    });
    let items = app
        .run(move |app| {
            let with_poster = |media: Media| {
                let poster = app.poster(&media).is_some();
                (media, poster)
            };
            let whole = |media: &Media| app.whole_file(media).is_ok();
            Ok(items.into_iter().filter(whole).map(with_poster).collect())
        })
        .await?;
    let choices = [7, 30, 90, LONGEST].map(|days| {
        let label = match days {
            LONGEST => "1 year".into(),
            _ => format!("{days} days"),
        };
        (days, label)
    });
    Ok(html(
        StatusCode::OK,
        &MediaPage {
            name: &app.config.name,
            page: "media",
            email: &account.email,
            admin: app.config.auth.administers(&account.email),
            base_url: app.config.link_base(&headers),
            version,
            query: place.query(),
            paged: place.before.is_some(),
            filters,
            orders,
            order,
            newest_first: Place::first(place.only, None),
            nothing,
            items,
            older,
            now,
            space,
            choices,
            newcomer,
        },
    ))
}

#[derive(Deserialize)]
struct Seen {
    seen: String,
}

/// With the person: after a sign-in in another tab a page must not take the files of somebody else.
fn library_version(app: &App, account: &Account) -> String {
    format!("{}-{}", account.public_id, app.changes.version(account.id))
}

/// Held until the library is another than the page has seen: 200 with its version, no files; 204 after a while. At
/// once to the page of another person.
async fn changes(
    State(app): State<App>,
    Person(account): Person,
    Query(Seen { seen }): Query<Seen>,
) -> Result<Response> {
    let known = seen
        .rsplit_once('-')
        .filter(|(person, _)| *person == account.public_id)
        .and_then(|(_, version)| version.parse().ok());
    if let Some(known) = known {
        let (now, id) = (app.now(), account.id);
        let ends: Option<i64> = app
            .db(move |db| {
                Ok(db.query_row(
                    "SELECT min(expires_at) FROM media
                     WHERE account_id = ? AND uploaded_at IS NOT NULL AND expires_at > ?",
                    [id, now],
                    |row| row.get(0),
                )?)
            })
            .await?;
        let end = ends.map_or(HOLD, |at| Duration::from_millis((at - now) as u64));
        let news = tokio::time::timeout(end.min(HOLD), app.changes.wait(id, known));
        if news.await.is_err() && end < HOLD {
            app.changes.add(id);
        }
    }
    let no_store = [(header::CACHE_CONTROL, "no-store")];
    let version = library_version(&app, &account);
    if version == seen {
        return Ok((StatusCode::NO_CONTENT, no_store).into_response());
    }
    Ok((no_store, version).into_response())
}

#[derive(Deserialize)]
struct Expiry {
    days: String,
}

async fn set_expiry(
    State(app): State<App>,
    Person(account): Person,
    Path(public_id): Path<String>,
    Query(place): Query<Place>,
    Form(form): Form<Expiry>,
) -> Result<Response> {
    let now = app.now();
    let days = form.days.parse().ok();
    let Some(days) = days.filter(|days| (1..=LONGEST).contains(days)) else {
        return Ok(message(
            &app,
            StatusCode::BAD_REQUEST,
            "Invalid expiry",
            "Choose one of the available durations.",
            ("Back", "/library"),
        ));
    };
    app.run(move |app| {
        let changed = app.conn().execute(
            "UPDATE media SET expires_at = ? WHERE public_id = ? AND account_id = ?
               AND uploaded_at IS NOT NULL AND expires_at > ?",
            params![now + days * DAY, public_id, account.id, now],
        )?;
        if changed > 0 {
            app.changes.add(account.id);
        }
        Ok(())
    })
    .await?;
    Ok(place.back().into_response())
}

async fn delete(
    State(app): State<App>,
    Person(account): Person,
    Query(place): Query<Place>,
    Form(form): Form<Vec<(String, String)>>,
) -> Result<Redirect> {
    for (name, public_id) in form {
        if name == "id" {
            let lock = app.locks.lock(&public_id).await;
            app.run(move |app| app.delete_media(lock, account.id, &public_id))
                .await?;
        }
    }
    Ok(place.back())
}

#[derive(Template)]
#[template(path = "devices.html")]
struct DevicesPage<'a> {
    name: &'a str,
    page: &'a str,
    email: &'a str,
    admin: bool,
    now: i64,
    devices: Vec<Device>,
    downloads: Vec<Download>,
    /// Where the page is open, for the app; and of links to pass on.
    address: &'a str,
    link_base: &'a str,
}

impl DevicesPage<'_> {
    fn files(&self, system: &System) -> Vec<(&'static str, Option<&Download>)> {
        client::files(&self.downloads, *system)
    }

    fn has(&self, system: &System) -> bool {
        self.downloads.iter().any(|file| file.system == *system)
    }
}

async fn show_devices(
    State(app): State<App>,
    Person(account): Person,
    headers: HeaderMap,
) -> Result<Response> {
    let session = auth::session_hash(&app, &headers);
    let downloads = app
        .run(|app| {
            Ok(app
                .config
                .client
                .as_deref()
                .map_or(vec![], client::downloads))
        })
        .await?;
    Ok(html(
        StatusCode::OK,
        &DevicesPage {
            name: &app.config.name,
            page: "devices",
            email: &account.email,
            admin: app.config.auth.administers(&account.email),
            now: app.now(),
            devices: devices::list(&app, account.id, session).await?,
            downloads,
            address: app.config.address(&headers),
            link_base: app.config.link_base(&headers),
        },
    ))
}

async fn revoke(
    State(app): State<App>,
    Person(account): Person,
    Path(device): Path<i64>,
) -> Result<Redirect> {
    devices::revoke(&app, account.id, device).await?;
    Ok(Redirect::to("/devices"))
}

async fn sign_out(State(app): State<App>, Person(account): Person) -> Result<Redirect> {
    devices::sign_out_everywhere(&app, account.id).await?;
    Ok(Redirect::to(auth::SIGNED_OUT_EVERYWHERE))
}

#[derive(Deserialize)]
struct Connect {
    port: String,
    state: String,
    challenge: String,
    device: String,
}

impl Connect {
    fn port(&self) -> Option<u16> {
        let name = self.device.trim();
        let valid = (1..=128).contains(&name.chars().count())
            && (1..=128).contains(&self.state.len())
            && self
                .state
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            && devices::valid_challenge(&self.challenge);
        self.port.parse().ok().filter(|port| valid && *port != 0)
    }
}

#[derive(Template)]
#[template(path = "connect.html")]
struct ConnectPage<'a> {
    name: &'a str,
    email: &'a str,
    device: &'a str,
    port: u16,
    state: &'a str,
    challenge: &'a str,
}

fn bad_connect(app: &App) -> Response {
    message(
        app,
        StatusCode::BAD_REQUEST,
        "Invalid connection link",
        "Start again from the app: Settings → Account → Connect.",
        ("Open Library", "/library"),
    )
}

async fn connect(
    State(app): State<App>,
    Person(account): Person,
    Query(request): Query<Connect>,
) -> Response {
    let Some(port) = request.port() else {
        return bad_connect(&app);
    };
    html_posting_to(
        StatusCode::OK,
        &ConnectPage {
            name: &app.config.name,
            email: &account.email,
            device: request.device.trim(),
            port,
            state: &request.state,
            challenge: &request.challenge,
        },
        &format!("http://127.0.0.1:{port}"),
    )
}

async fn confirm_connect(
    State(app): State<App>,
    _: Person,
    headers: HeaderMap,
    Form(request): Form<Connect>,
) -> Response {
    let Some(port) = request.port() else {
        return bad_connect(&app);
    };
    let device = request.device.trim().to_owned();
    let code = match devices::issue_code(&app, &headers, device, request.challenge).await {
        Ok(Some(code)) => code,
        Ok(None) => return Redirect::to("/auth/login").into_response(),
        Err(error) => return error.into_response(),
    };
    let target = format!(
        "http://127.0.0.1:{port}/?code={code}&state={}",
        request.state
    );
    ([(header::CACHE_CONTROL, "no-store")], Redirect::to(&target)).into_response()
}

/// The time of today, else the day: app.js knows which.
pub fn recent(at: &Option<i64>) -> String {
    moment(&at.unwrap_or_default(), "recent")
}

/// Shown in UTC until app.js puts it into the zone of the visitor.
pub fn moment(at: &i64, precision: &str) -> String {
    let time = DateTime::from_timestamp_millis(*at).unwrap_or_default();
    let text = time.format("%b %-d, %Y");
    format!(r#"<time data-at="{at}" data-precision="{precision}">{text}</time>"#)
}

pub fn until(at: &i64) -> String {
    format!("<span>Link ends {}</span>", moment(at, "day"))
}
