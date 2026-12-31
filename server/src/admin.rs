//! Management of the server for the addresses in PAPERSHOT_ADMINS. An administrator sees numbers and the addresses of
//! people, never their pictures, names of files or links. Who has a link already is told whose file it opens.

use std::borrow::Borrow;
use std::collections::HashMap;

use askama::Template;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::any;
use axum::{Form, Router};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;

use crate::app::{App, DAY};
use crate::auth::{self, Account, Reason, Refusal};
use crate::client::{self, Download, System};
use crate::devices::{self, Build, Device};
use crate::error::Result;
use crate::pages::{html, message, moment};
use crate::public::missing;
use crate::space::{self, Limit, Space};
use crate::telemetry::{self, Event, Period, Snapshot};

const CHART_DAYS: usize = 14;
const WEEK: i64 = 7 * DAY;
const MONTH: i64 = 30 * DAY;
/// Strangers with an account at the sign-in service must not push the rest off the overview.
const REFUSED_ON_OVERVIEW: usize = 3;

pub fn router(app: &App) -> Router<App> {
    // Not get() and post(): to other methods axum answers with `Allow` outside of all layers, which tells of the page.
    let other = any(missing);
    Router::new()
        .route("/admin", other.clone().get(overview))
        .route("/admin/find", other.clone().post(find))
        .route("/admin/files/{id}/delete", other.clone().post(delete_file))
        .route("/admin/system", other.clone().get(system))
        .route("/admin/people", other.clone().get(directory))
        .route("/admin/space", other.clone().post(set_common_limit))
        .route("/admin/people/{id}", other.clone().get(person))
        .route("/admin/people/{id}/space", other.clone().post(set_limit))
        .route("/admin/people/{id}/sign-out", other.clone().post(sign_out))
        .route(
            "/admin/people/{id}/delete-files",
            other.clone().post(delete_files),
        )
        .route(
            "/admin/people/{id}/devices/{device}/revoke",
            other.clone().post(revoke),
        )
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            auth::same_origin,
        ))
        // The outer one: a wrong origin or method must not tell others that the section exists.
        .route_layer(middleware::from_fn_with_state(app.clone(), administrators))
}

async fn administrators(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    let account = auth::session(&app, request.headers()).await?;
    let Some(account) = account.filter(|account| app.config.auth.administers(&account.email))
    else {
        return Ok(missing(State(app)).await);
    };
    request.extensions_mut().insert(account);
    Ok(next.run(request).await)
}

#[derive(Clone, Copy, Default)]
struct Sum {
    files: u64,
    bytes: u64,
}

impl Sum {
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }
}

const KINDS: [(&str, &str); 3] = [
    ("picture", "pictures"),
    ("GIF", "GIFs"),
    ("video", "videos"),
];

fn kind(content_type: &str) -> usize {
    match content_type {
        "image/gif" => 1,
        "video/mp4" => 2,
        _ => 0,
    }
}

#[derive(Default)]
struct Survey {
    all: Sum,
    kinds: [Sum; 3],
    /// Of the upload, in UTC; today is the last.
    days: [Sum; CHART_DAYS],
    week: Sum,
    /// In the next 7 days.
    expiring: Sum,
    last_expiry: i64,
    people: HashMap<i64, (Sum, i64)>,
    unfinished: u64,
}

impl Survey {
    /// One pass over the table, of one person or of all.
    fn take(db: &Connection, now: i64, person: Option<i64>) -> Result<Self> {
        let mut survey = Self::default();
        let of = if person.is_some() {
            "account_id = ?1"
        } else {
            "?1 IS NULL"
        };
        let sql = format!(
            "SELECT account_id, content_type, size_bytes, uploaded_at, expires_at FROM media
             WHERE {of} AND expires_at > ?2"
        );
        let mut statement = db.prepare(&sql)?;
        let mut rows = statement.query((person, now))?;
        while let Some(row) = rows.next()? {
            let Some(uploaded_at) = row.get::<_, Option<i64>>(3)? else {
                survey.unfinished += 1;
                continue;
            };
            let bytes = row.get::<_, i64>(2)? as u64;
            let expires_at = row.get::<_, i64>(4)?;
            survey.all.add(bytes);
            survey.kinds[kind(row.get_ref(1)?.as_str().unwrap_or_default())].add(bytes);
            let age = usize::try_from(now / DAY - uploaded_at / DAY).unwrap_or(0);
            if age < CHART_DAYS {
                survey.days[CHART_DAYS - 1 - age].add(bytes);
            }
            if uploaded_at > now - WEEK {
                survey.week.add(bytes);
            }
            if expires_at < now + WEEK {
                survey.expiring.add(bytes);
            }
            survey.last_expiry = expires_at.max(survey.last_expiry);
            let (sum, last) = survey.people.entry(row.get(0)?).or_default();
            sum.add(bytes);
            *last = uploaded_at.max(*last);
        }
        Ok(survey)
    }
}

struct Person {
    id: i64,
    /// Of the latest sign-in.
    email: String,
    /// With those of the other ways to sign in.
    emails: Vec<String>,
    created_at: i64,
    seen_at: i64,
    /// None in it: an app that does not tell its version.
    apps: Vec<Option<Build>>,
    files: Sum,
    space: Space,
    /// Its own limit instead of the common one.
    own_limit: bool,
    /// Why the lists of today let one of the addresses in.
    access: Option<String>,
    admin: bool,
}

impl Person {
    fn role(&self) -> &'static str {
        match (&self.access, self.admin) {
            (None, _) => "No access",
            (_, true) => "Admin",
            _ => "Member",
        }
    }

    fn seen(&self, now: &i64) -> bool {
        self.seen_at > now - MONTH
    }

    /// The different ones, and whether there is a newer one.
    fn versions(&self, offered: &[Download]) -> Vec<(&str, bool)> {
        let mut versions: Vec<_> = self
            .apps
            .iter()
            .map(|build| match build {
                Some(build) => (&*build.version, build.is_old(offered) == Some(true)),
                None => ("Unknown", false),
            })
            .collect();
        versions.sort();
        versions.dedup();
        versions
    }
}

/// Sorted by the space they use.
fn people(app: &App, survey: &Survey, only: Option<i64>) -> Result<Vec<Person>> {
    let db = app.conn();
    let common = space::common(&db)?;
    let mut apps: HashMap<i64, (Vec<Option<Build>>, i64)> = HashMap::new();
    let mut statement = db.prepare(
        "SELECT w.account_id, d.last_used_at, d.app_system, d.app_version
         FROM device d JOIN sign_in w ON w.id = d.sign_in_id WHERE d.created_at > ?",
    )?;
    let mut rows = statement.query([app.now() - devices::LIFETIME])?;
    while let Some(row) = rows.next()? {
        let (builds, used_at) = apps.entry(row.get(0)?).or_default();
        builds.push(Build::from_row(row)?);
        *used_at = row.get::<_, i64>(1)?.max(*used_at);
    }
    let mut ways: HashMap<i64, Vec<String>> = HashMap::new();
    let mut statement =
        db.prepare("SELECT account_id, email FROM sign_in ORDER BY signed_in_at DESC, id DESC")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        ways.entry(row.get(0)?).or_default().push(row.get(1)?);
    }
    let mut statement = db.prepare(
        "SELECT a.id, a.created_at, max(a.created_at, ifnull(s.until, 0) - ?1),
                a.space_limit_bytes, ifnull(m.used, 0)
         FROM account a
         LEFT JOIN (SELECT account_id, sum(size_bytes) AS used
                    FROM media WHERE expires_at > ?3 GROUP BY account_id) m ON m.account_id = a.id
         LEFT JOIN (SELECT w.account_id, max(s.expires_at) AS until
                    FROM session s JOIN sign_in w ON w.id = s.sign_in_id GROUP BY w.account_id) s ON s.account_id = a.id
         WHERE ?2 IS NULL OR a.id = ?2",
    )?;
    let auth = &app.config.auth;
    let mut people = statement
        .query_map((auth::SESSION_DAYS * DAY, only, app.now()), |row| {
            let own = space::own(row.get(3)?);
            let id = row.get(0)?;
            let emails = ways.remove(&id).unwrap_or_default();
            let (files, uploaded_at) = survey.people.get(&id).copied().unwrap_or_default();
            let (apps, used_at) = apps.remove(&id).unwrap_or_default();
            Ok(Person {
                id,
                created_at: row.get(1)?,
                seen_at: uploaded_at.max(used_at).max(row.get(2)?),
                apps,
                files,
                space: Space {
                    used: row.get::<_, i64>(4)? as u64,
                    limit: own.unwrap_or(common),
                },
                own_limit: own.is_some(),
                access: emails.iter().find_map(|email| auth.why(email)),
                admin: emails.iter().any(|email| auth.administers(email)),
                email: emails.first().cloned().unwrap_or_default(),
                emails,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    people.sort_by(|a, b| (b.space.used, &a.email).cmp(&(a.space.used, &b.email)));
    Ok(people)
}

fn offered(app: &App) -> Vec<Download> {
    app.config
        .client
        .as_deref()
        .map_or(vec![], client::downloads)
}

pub fn dotted(version: &[u32; 3]) -> String {
    version.map(|number| number.to_string()).join(".")
}

/// The application of one system in the folder `Client`.
struct Offer {
    title: &'static str,
    name: &'static str,
    /// Its version and address.
    download: Option<(String, String)>,
    update: Option<String>,
    fault: Option<String>,
}

fn offers(app: &App, offered: &[Download]) -> Vec<Offer> {
    let offer = |system: System| {
        let download = offered.iter().find(|download| download.system == system);
        let folder = app.config.client.as_deref();
        let update = folder.and_then(|folder| client::update(folder, system));
        let version = update.as_ref().and_then(|update| update.version);
        let fault = match (&update, version, download) {
            (Some(update), ..) if !update.whole => Some("The update is not complete.".into()),
            (_, Some(version), Some(download)) if version < download.version => Some(format!(
                "The download is {}, the update file still says {}.",
                dotted(&download.version),
                dotted(&version)
            )),
            _ => None,
        };
        Offer {
            title: system.title(),
            name: system.name(),
            download: download.map(|download| {
                let address = format!("{}/updates/{}", app.config.base_url(), download.file);
                (dotted(&download.version), address)
            }),
            update: update.map(|_| version.as_ref().map_or("Unreadable".into(), dotted)),
            fault,
        }
    };
    System::ALL.map(offer).into()
}

struct Disk {
    used: u64,
    free: u64,
    reserve: u64,
    /// The published files.
    files: u64,
    largest_allowed: u64,
}

impl Disk {
    fn take(app: &App, survey: &Survey) -> Result<Self> {
        let (used, free) = app.disk()?;
        Ok(Self {
            used,
            free,
            reserve: app.config.reserve_bytes,
            files: survey.all.bytes,
            largest_allowed: app.config.max_file_bytes,
        })
    }

    fn other(&self) -> u64 {
        self.used.saturating_sub(self.files)
    }

    fn total(&self) -> u64 {
        self.used + self.free
    }

    /// In thousandths of the disk, for the bar.
    fn part(&self, bytes: impl Borrow<u64>) -> u64 {
        let all = u128::from(self.total().max(1));
        (u128::from(*bytes.borrow()) * 1000 / all).min(1000) as u64
    }

    fn refuses(&self) -> bool {
        self.free <= self.reserve
    }

    fn room(&self) -> u64 {
        self.free.saturating_sub(self.reserve)
    }

    fn refuses_large(&self) -> bool {
        self.room() < self.largest_allowed
    }

    /// Another week like the last one does not fit, with what expires in it gone. Where as much goes as comes it is
    /// silent.
    fn is_short(&self, survey: &Survey) -> bool {
        self.room() + survey.expiring.bytes < survey.week.bytes
    }
}

/// Something to do, with one link to its remedy.
struct Notice {
    /// Else somebody waits.
    fault: bool,
    title: String,
    at: Option<i64>,
    text: String,
    link: &'static str,
    action: &'static str,
}

fn notices(
    disk: &Disk,
    survey: &Survey,
    process: &Snapshot,
    offers: &[Offer],
    refusals: &[Refusal],
) -> Vec<Notice> {
    let fault = |title: String, text: String, link, action| Notice {
        fault: true,
        title,
        at: None,
        text,
        link,
        action,
    };
    let mut notices = vec![];
    let space = "/admin/system#disk";
    if disk.refuses() {
        let text = format!(
            "{} are free, {} stay in reserve. Files of the server take {}, everything else {}.",
            size(disk.free),
            size(disk.reserve),
            size(disk.files),
            size(disk.other())
        );
        let title = "Uploads are refused: the disk is full.".into();
        notices.push(fault(title, text, space, "What helps"));
    } else if disk.refuses_large() {
        let text = format!(
            "Only files up to {} fit above the reserve, {} are allowed.",
            size(disk.room()),
            size(disk.largest_allowed)
        );
        let title = "Large uploads are refused: the disk is almost full.".into();
        notices.push(fault(title, text, space, "What helps"));
    } else if disk.is_short(survey) {
        let text = format!(
            "{} are free above the reserve. {} came in within 7 days, {} expire in the next 7.",
            size(disk.room()),
            size(survey.week.bytes),
            size(survey.expiring.bytes)
        );
        let title = "The disk is getting full.".into();
        notices.push(fault(title, text, space, "What helps"));
    }
    let errors = process.day.count(Event::Error);
    if errors > 0 {
        let title = match errors {
            1 => "1 error in the last 24 hours.".into(),
            _ => format!("{} errors in the last 24 hours.", count(errors)),
        };
        let last = process.failures.first();
        notices.push(Notice {
            at: last.map(|failure| failure.last_at),
            ..fault(
                title,
                last.map_or(String::new(), |last| {
                    let (first, rest) = last.reason.split_at(1);
                    format!("The last: {}{rest}", first.to_lowercase())
                }),
                "/admin/system#errors",
                "All errors",
            )
        });
    }
    let failed = process.day.count(Event::SignInFailed);
    if failed > 0 {
        notices.push(fault(
            format!("Sign-ins failed in the last 24 hours: {}.", count(failed)),
            "The sign-in service did not confirm who it was. The log says why.".into(),
            "/admin/system#process",
            "Numbers",
        ));
    }
    for offer in offers {
        if let Some(why) = &offer.fault {
            notices.push(fault(
                format!("{} gets no update.", offer.title),
                why.clone(),
                "/admin/system#app",
                "What helps",
            ));
        }
    }
    for refusal in refusals.iter().take(REFUSED_ON_OVERVIEW) {
        notices.push(Notice {
            fault: false,
            title: format!("{} could not sign in.", refusal.who()),
            at: Some(refusal.at),
            text: reason(refusal).into(),
            link: "/admin/people#refused",
            action: "What to do",
        });
    }
    if let Some(more @ 1..) = refusals.len().checked_sub(REFUSED_ON_OVERVIEW) {
        notices.push(Notice {
            fault: false,
            title: format!("{more} more could not sign in."),
            at: None,
            text: String::new(),
            link: "/admin/people#refused",
            action: "All of them",
        });
    }
    notices
}

fn reason(refusal: &Refusal) -> &'static str {
    match refusal.reason {
        Reason::Unconfirmed => "The sign-in service has not confirmed the address",
        Reason::Unlisted => "The address is on no list",
        Reason::Unmanaged => "A private Google account under a company address",
    }
}

#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewPage<'a> {
    name: &'a str,
    page: &'a str,
    tab: &'a str,
    email: &'a str,
    admin: bool,
    now: i64,
    /// Nothing was ever uploaded.
    first: bool,
    address: &'a str,
    who: String,
    notices: Vec<Notice>,
    survey: Survey,
    people: Vec<Person>,
    offered: Vec<Download>,
    disk: Disk,
    process: Snapshot,
}

impl OverviewPage<'_> {
    fn seen(&self) -> usize {
        let seen = self.people.iter().filter(|person| person.seen(&self.now));
        seen.count()
    }

    /// The number and what it is of.
    fn apps(&self) -> (String, String) {
        let who = self.people.iter().filter(|person| person.access.is_some());
        let apps: Vec<_> = who.flat_map(|person| &person.apps).collect();
        let all = apps.len();
        if self.offered.is_empty() {
            return (all.to_string(), "Nothing in Client".into());
        }
        if all == 0 {
            return ("0".into(), "Nobody has connected one".into());
        }
        let old = |build: &&Option<Build>| build.as_ref()?.is_old(&self.offered);
        let new = apps.iter().filter(|build| old(build) == Some(false));
        let new = new.count();
        let unknown = apps.iter().filter(|build| old(build).is_none()).count();
        let first = &self.offered[0].version;
        let same = self.offered.iter().all(|other| other.version == *first);
        let mut text = if same {
            format!("on {} or newer", dotted(first))
        } else {
            "as new as the download".into()
        };
        if unknown > 0 {
            text += &format!(", {unknown} unknown");
        }
        (format!("{new} of {all}"), text)
    }

    /// The month, the day, its files and the height of its bar in hundredths.
    fn chart(&self) -> Vec<(String, String, Sum, u64)> {
        let most = self.survey.days.iter().map(|day| day.files).max();
        let most = most.unwrap_or(0).max(1);
        let days = self.survey.days.iter().enumerate();
        days.map(|(index, sum)| {
            let at = self.now - (CHART_DAYS - 1 - index) as i64 * DAY;
            let date = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
            let height = (sum.files * 100).div_ceil(most);
            (
                date.format("%b").to_string(),
                date.format("%-d").to_string(),
                *sum,
                height,
            )
        })
        .collect()
    }
}

/// The numbers of the process go back to its start only.
fn since(process: &Snapshot, now: i64) -> &'static str {
    if process.started_at > now - DAY {
        "since the start of the server"
    } else {
        "in 24 hours"
    }
}

async fn overview(
    State(app): State<App>,
    Extension(account): Extension<Account>,
) -> Result<Response> {
    app.run(move |app| {
        let now = app.now();
        let survey = Survey::take(&app.conn(), now, None)?;
        let disk = Disk::take(app, &survey)?;
        let offered = offered(app);
        let process = telemetry::snapshot();
        let refusals = auth::refusals(app).clone();
        let ever = "SELECT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'media')";
        let ever: bool = app.conn().query_row(ever, [], |row| row.get(0))?;
        Ok(html(
            StatusCode::OK,
            &OverviewPage {
                name: &app.config.name,
                page: "server",
                tab: "overview",
                email: &account.email,
                admin: true,
                now,
                first: !ever,
                address: app.config.base_url(),
                who: app.config.auth.who(),
                notices: notices(&disk, &survey, &process, &offers(app, &offered), &refusals),
                people: people(app, &survey, None)?,
                survey,
                offered,
                disk,
                process,
            },
        ))
    })
    .await
}

#[derive(Deserialize)]
struct Find {
    what: String,
}

enum Answer {
    /// No link of this server.
    Foreign,
    Nothing,
    Found(Found),
    Deleted(Found),
}

struct Found {
    /// Of the row: the id in the link stays out of the page.
    id: i64,
    account: i64,
    owner: String,
    kind: usize,
    bytes: u64,
    uploaded_at: i64,
    expires_at: i64,
}

#[derive(Template)]
#[template(path = "file.html")]
struct FilePage<'a> {
    name: &'a str,
    page: &'a str,
    tab: &'a str,
    email: &'a str,
    admin: bool,
    addresses: &'a [String],
    answer: Answer,
}

fn file_page(app: &App, email: &str, answer: Answer) -> Response {
    let page = FilePage {
        name: &app.config.name,
        page: "server",
        tab: "overview",
        email,
        admin: true,
        addresses: &app.config.addresses,
        answer,
    };
    html(StatusCode::OK, &page)
}

/// The published file with this value in the column, and the id of its link.
fn file(app: &App, column: &str, value: impl rusqlite::ToSql) -> Result<Option<(Found, String)>> {
    let sql = format!(
        "SELECT m.id, m.account_id,
                (SELECT email FROM sign_in WHERE account_id = m.account_id ORDER BY signed_in_at DESC, id DESC),
                m.content_type, m.size_bytes, m.uploaded_at, m.expires_at, m.public_id
         FROM media m
         WHERE m.{column} = ? AND m.uploaded_at IS NOT NULL AND m.expires_at > ?"
    );
    let found = |row: &rusqlite::Row| {
        let found = Found {
            id: row.get(0)?,
            account: row.get(1)?,
            owner: row.get(2)?,
            kind: kind(row.get_ref(3)?.as_str().unwrap_or_default()),
            bytes: row.get::<_, i64>(4)? as u64,
            uploaded_at: row.get(5)?,
            expires_at: row.get(6)?,
        };
        Ok((found, row.get(7)?))
    };
    let db = app.conn();
    Ok(db.query_row(&sql, (value, app.now()), found).optional()?)
}

/// By post: a link in an address would stay in the history and in the log of the proxy.
async fn find(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Form(form): Form<Find>,
) -> Result<Response> {
    let what = form.what.trim().to_owned();
    if !what.contains(['/', ':']) {
        return list(&app, admin, Show::All, what.to_lowercase()).await;
    }
    let Some(id) = app.config.id_in(&what) else {
        return Ok(file_page(&app, &admin.email, Answer::Foreign));
    };
    let answer = match app.run(move |app| file(app, "public_id", id)).await? {
        Some((found, _)) => {
            println!(
                "INFO administrator {} looked up a file of account {}",
                admin.id, found.account
            );
            Answer::Found(found)
        }
        None => Answer::Nothing,
    };
    Ok(file_page(&app, &admin.email, answer))
}

async fn delete_file(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let mut answer = Answer::Nothing;
    if let Some((found, id)) = app.run(move |app| file(app, "id", id)).await? {
        let (lock, account) = (app.locks.lock(&id).await, found.account);
        if app
            .run(move |app| app.delete_media(lock, account, &id))
            .await?
        {
            println!(
                "INFO administrator {} deleted a file of account {account}",
                admin.id
            );
            answer = Answer::Deleted(found);
        }
    }
    Ok(file_page(&app, &admin.email, answer))
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    All,
    Recent,
    Near,
    Left,
}

impl Show {
    fn takes(self, person: &Person, now: i64) -> bool {
        match self {
            Self::All => true,
            Self::Recent => person.seen(&now),
            Self::Near => person.space.is_near(),
            Self::Left => person.access.is_none(),
        }
    }
}

#[derive(Template)]
#[template(path = "people.html")]
struct PeoplePage<'a> {
    name: &'a str,
    page: &'a str,
    tab: &'a str,
    email: &'a str,
    admin: bool,
    address: &'a str,
    who: String,
    refusals: Vec<Refusal>,
    offered: Vec<Download>,
    /// The filter, its name, its address and how many it takes.
    filters: Vec<(Show, &'a str, &'a str, usize)>,
    show: Show,
    /// A part of an address.
    what: String,
    everybody: usize,
    limit: Limit,
    /// How many have their own limit, and how many use more than they may.
    own: u64,
    over: u64,
    people: Vec<Person>,
}

#[derive(Deserialize)]
struct Filter {
    show: Option<String>,
}

async fn directory(
    State(app): State<App>,
    Extension(account): Extension<Account>,
    Query(filter): Query<Filter>,
) -> Result<Response> {
    let show = match filter.show.as_deref() {
        Some("recent") => Show::Recent,
        Some("near") => Show::Near,
        Some("left") => Show::Left,
        _ => Show::All,
    };
    list(&app, account, show, String::new()).await
}

async fn list(app: &App, account: Account, show: Show, what: String) -> Result<Response> {
    app.run(move |app| {
        let now = app.now();
        let survey = Survey::take(&app.conn(), now, None)?;
        let mut people = people(app, &survey, None)?;
        let filter = |show: Show, title, address| {
            let taken = people.iter().filter(|person| show.takes(person, now));
            (show, title, address, taken.count())
        };
        let filters = vec![
            filter(Show::All, "All", "/admin/people#list"),
            filter(
                Show::Recent,
                "Seen in 30 days",
                "/admin/people?show=recent#list",
            ),
            filter(Show::Near, "Near the limit", "/admin/people?show=near#list"),
            filter(Show::Left, "No access", "/admin/people?show=left#list"),
        ];
        let everybody = people.len();
        let limit = space::common(&app.conn())?;
        let own = people.iter().filter(|person| person.own_limit).count() as u64;
        let over = people.iter().filter(|person| person.space.is_over());
        let over = over.count() as u64;
        people.retain(|person| {
            let named = person.emails.iter().any(|email| email.contains(&what));
            show.takes(person, now) && named
        });
        Ok(html(
            StatusCode::OK,
            &PeoplePage {
                name: &app.config.name,
                page: "server",
                tab: "people",
                email: &account.email,
                admin: true,
                address: app.config.base_url(),
                who: app.config.auth.who(),
                refusals: auth::refusals(app).clone(),
                offered: offered(app),
                filters,
                show,
                what,
                everybody,
                limit,
                own,
                over,
                people,
            },
        ))
    })
    .await
}

#[derive(Template)]
#[template(path = "system.html")]
struct SystemPage<'a> {
    name: &'a str,
    page: &'a str,
    tab: &'a str,
    email: &'a str,
    admin: bool,
    survey: Survey,
    disk: Disk,
    offers: Vec<Offer>,
    process: Snapshot,
    settings: Vec<(&'static str, &'static str, String)>,
}

impl SystemPage<'_> {
    fn numbers(&self) -> Vec<(&'static str, String, String)> {
        let row = |name, text: &dyn Fn(&Period) -> String| {
            (name, text(&self.process.hour), text(&self.process.day))
        };
        let events = |name, event| row(name, &|period| count(period.count(event)));
        vec![
            events("Requests", Event::Request),
            events("Errors", Event::Error),
            events("Sign-ins failed", Event::SignInFailed),
            row("Processor, of one core", &|period| {
                format!("{:.2}%", period.cpu_percent)
            }),
        ]
    }
}

async fn system(
    State(app): State<App>,
    Extension(account): Extension<Account>,
) -> Result<Response> {
    app.run(move |app| {
        let survey = Survey::take(&app.conn(), app.now(), None)?;
        Ok(html(
            StatusCode::OK,
            &SystemPage {
                name: &app.config.name,
                page: "server",
                tab: "system",
                email: &account.email,
                admin: true,
                disk: Disk::take(app, &survey)?,
                survey,
                offers: offers(app, &offered(app)),
                process: telemetry::snapshot(),
                settings: app.config.settings(),
            },
        ))
    })
    .await
}

#[derive(Template)]
#[template(path = "person.html")]
struct PersonPage<'a> {
    name: &'a str,
    page: &'a str,
    tab: &'a str,
    email: &'a str,
    admin: bool,
    person: Person,
    common: Limit,
    survey: Survey,
    browsers: u64,
    devices: Vec<Device>,
    offered: Vec<Download>,
}

impl PersonPage<'_> {
    fn kinds(&self) -> String {
        let kinds = self.survey.kinds.iter().zip(KINDS);
        let some = kinds.filter(|(sum, _)| sum.files > 0);
        let some = some.map(|(sum, names)| several(sum.files, &names));
        some.collect::<Vec<_>>().join(", ")
    }
}

async fn person(
    State(app): State<App>,
    Extension(account): Extension<Account>,
    Path(id): Path<String>,
) -> Result<Response> {
    let id = id.parse().unwrap_or(0);
    let found = app
        .run(move |app| {
            let survey = Survey::take(&app.conn(), app.now(), Some(id))?;
            let Some(person) = people(app, &survey, Some(id))?.pop() else {
                return Ok(None);
            };
            let browsers = "SELECT count(*) FROM session s JOIN sign_in w ON w.id = s.sign_in_id
                 WHERE w.account_id = ? AND s.expires_at > ?";
            let browsers: i64 = app
                .conn()
                .query_row(browsers, [id, app.now()], |row| row.get(0))?;
            let common = space::common(&app.conn())?;
            Ok(Some((
                person,
                common,
                survey,
                browsers as u64,
                offered(app),
            )))
        })
        .await?;
    let Some((person, common, survey, browsers, offered)) = found else {
        return Ok(missing(State(app)).await);
    };
    Ok(html(
        StatusCode::OK,
        &PersonPage {
            name: &app.config.name,
            page: "server",
            tab: "people",
            email: &account.email,
            admin: true,
            devices: devices::list(&app, id, None).await?,
            person,
            common,
            survey,
            browsers,
            offered,
        },
    ))
}

fn back(person: i64) -> Response {
    Redirect::to(&format!("/admin/people/{person}")).into_response()
}

#[derive(Deserialize)]
struct LimitForm {
    limit: String,
    gb: String,
}

impl LimitForm {
    /// The outer None: not accepted; the next one: the common limit.
    fn read(&self) -> Option<Option<Limit>> {
        match self.limit.as_str() {
            "common" => Some(None),
            "none" => Some(Some(None)),
            _ => space::from_gigabytes(&self.gb).map(|bytes| Some(Some(bytes))),
        }
    }
}

fn limit_words(limit: Option<Limit>) -> String {
    match limit {
        None => "the common one".into(),
        Some(None) => "none".into(),
        Some(Some(bytes)) => space::short(bytes),
    }
}

fn bad_limit(app: &App, back: &str) -> Response {
    message(
        app,
        StatusCode::BAD_REQUEST,
        "Limit not accepted",
        "Give a number of GB, 0.01 at least.",
        ("Back", back),
    )
}

async fn set_common_limit(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Form(form): Form<LimitForm>,
) -> Result<Response> {
    let back = "/admin/people#space";
    let Some(Some(limit)) = form.read() else {
        return Ok(bad_limit(&app, back));
    };
    app.db(move |db| space::set_common(db, limit)).await?;
    println!(
        "INFO administrator {} set the common space limit: {}",
        admin.id,
        limit_words(Some(limit))
    );
    Ok(Redirect::to(back).into_response())
}

async fn set_limit(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Path(person): Path<i64>,
    Form(form): Form<LimitForm>,
) -> Result<Response> {
    let back = format!("/admin/people/{person}#space");
    let Some(limit) = form.read() else {
        return Ok(bad_limit(&app, &back));
    };
    let set = app.db(move |db| space::set_own(db, person, limit));
    if !set.await? {
        return Ok(missing(State(app)).await);
    }
    println!(
        "INFO administrator {} set the space limit of account {person}: {}",
        admin.id,
        limit_words(limit)
    );
    Ok(Redirect::to(&back).into_response())
}

async fn sign_out(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Path(person): Path<i64>,
) -> Result<Response> {
    devices::sign_out_everywhere(&app, person).await?;
    println!(
        "INFO administrator {} signed out account {person}",
        admin.id
    );
    if admin.id == person {
        return Ok(Redirect::to(auth::SIGNED_OUT_EVERYWHERE).into_response());
    }
    Ok(back(person))
}

async fn revoke(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Path((person, device)): Path<(i64, i64)>,
) -> Result<Response> {
    devices::revoke(&app, person, device).await?;
    println!(
        "INFO administrator {} revoked a device of account {person}",
        admin.id
    );
    Ok(back(person))
}

async fn delete_files(
    State(app): State<App>,
    Extension(admin): Extension<Account>,
    Path(person): Path<i64>,
) -> Result<Response> {
    let ids = app
        .db(move |db| {
            Ok(db
                .prepare("SELECT public_id FROM media WHERE account_id = ?")?
                .query_map([person], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await?;
    let (mut deleted, mut left) = (0, 0);
    for id in ids {
        let lock = app.locks.lock(&id).await;
        let result = app.run(move |app| app.delete_media(lock, person, &id));
        match result.await {
            Ok(found) => deleted += u64::from(found),
            Err(error) => {
                left += 1;
                telemetry::error("Deleting a file failed", format!("delete: {error}"));
            }
        }
    }
    println!(
        "INFO administrator {} deleted {deleted} files of account {person}, {left} failed",
        admin.id
    );
    if left == 0 {
        return Ok(back(person));
    }
    let text = format!(
        "{} could not be deleted, the log of the server says why. Their links have ended, and the server tries again every minute.",
        count(left)
    );
    let page = format!("/admin/people/{person}");
    Ok(message(
        &app,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Not all files are deleted",
        &text,
        ("Back", &page),
    ))
}

fn count(number: impl Borrow<u64>) -> String {
    let digits = number.borrow().to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn several(number: impl Borrow<u64>, (one, many): &(&str, &str)) -> String {
    let number = number.borrow();
    format!(
        "{} {}",
        count(number),
        if *number == 1 { one } else { many }
    )
}

/// In decimal units, like the disk makers and `PAPERSHOT_RESERVE_GB`.
pub fn size(bytes: impl Borrow<u64>) -> String {
    let mut value = *bytes.borrow() as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 999.5 {
            break;
        }
        value /= 1000.0;
        unit = next;
    }
    let digits = usize::from(unit != "B" && value < 9.95);
    format!("{value:.digits$} {unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_is_not_well_while_an_allowed_file_does_not_fit() {
        let said = |free| {
            let disk = Disk {
                used: 0,
                free,
                reserve: 1_000,
                files: 0,
                largest_allowed: 500,
            };
            let survey = Survey::default();
            let notices = notices(&disk, &survey, &telemetry::snapshot(), &[], &[]);
            let disk = notices
                .into_iter()
                .find(|notice| notice.link.ends_with("#disk"));
            disk.map(|notice| notice.title + &notice.text)
        };
        assert!(said(1_000).unwrap().starts_with("Uploads are refused"));
        assert!(said(1_499).unwrap().contains("up to 499 B"));
        assert_eq!(said(1_500), None);
    }
}
