use axum::extract::{FromRequestParts, State};
use axum::http::{HeaderMap, StatusCode, header, request::Parts};
use axum::response::IntoResponse;
use axum::routing::{delete, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

use crate::app::{App, DAY, secret};
use crate::auth::{self, Account, hash};
use crate::client::{self, Download, System};
use crate::error::{Code, Error, Result, refuse};
use crate::uploads::JsonBody;

pub const LIFETIME: i64 = 90 * DAY;
const CODE_MS: i64 = 60 * 1000;
const LAST_USED_MS: i64 = 60 * 60 * 1000;
const ENDS_SOON: i64 = 14 * DAY;
const NAME_LENGTH: usize = 64;

pub type Codes = Mutex<HashMap<String, Connect>>;

/// Good only as long as the session it was given to.
pub struct Connect {
    session: String,
    account: i64,
    device: String,
    challenge: String,
    expires_at: i64,
}

pub fn valid_challenge(challenge: &str) -> bool {
    BASE64_URL_SAFE_NO_PAD
        .decode(challenge)
        .is_ok_and(|bytes| bytes.len() == 32)
}

fn s256(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// None without a session. The database is locked before the codes, here as in the two below: a sign-out everywhere
/// comes either before all of this or after it.
pub async fn issue_code(
    app: &App,
    headers: &HeaderMap,
    device: String,
    challenge: String,
) -> Result<Option<String>> {
    let Some(session) = auth::session_hash(app, headers) else {
        return Ok(None);
    };
    app.run(move |app| {
        let db = app.conn();
        let Some(account) = auth::account_of(app, &db, &session)? else {
            return Ok(None);
        };
        let code = secret::<32>();
        let mut codes = app.codes.lock().unwrap();
        codes.retain(|_, code| code.expires_at > app.now());
        codes.insert(
            code.clone(),
            Connect {
                session,
                account: account.id,
                device,
                challenge,
                expires_at: app.now() + CODE_MS,
            },
        );
        Ok(Some(code))
    })
    .await
}

/// Browsers, apps and what is being connected right now.
pub async fn sign_out_everywhere(app: &App, account: i64) -> Result<()> {
    app.run(move |app| {
        let db = app.conn();
        let both = db.unchecked_transaction()?;
        for table in ["session", "device"] {
            let all = format!(
                "DELETE FROM {table} WHERE sign_in_id IN (SELECT id FROM sign_in WHERE account_id = ?)"
            );
            both.execute(&all, [account])?;
        }
        both.commit()?;
        let mut codes = app.codes.lock().unwrap();
        codes.retain(|_, code| code.account != account);
        Ok(())
    })
    .await
}

pub fn router() -> Router<App> {
    Router::new()
        .route("/api/1/token", post(exchange))
        .route("/api/1/device", delete(disconnect))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exchange {
    code: String,
    code_verifier: String,
    /// The name of the computer, here and not at the connect page: addresses stay in histories and logs of proxies.
    device: Option<String>,
}

/// On one line and without marks that turn the text around it.
fn plain_name(name: &str) -> Option<String> {
    let turns = |c: &char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name = name.trim().chars().filter(|c| !c.is_control() && !turns(c));
    let name: String = name.take(NAME_LENGTH).collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    token: String,
    account_id: String,
    email: String,
}

async fn exchange(
    State(app): State<App>,
    headers: HeaderMap,
    JsonBody(request): JsonBody<Exchange>,
) -> Result<impl IntoResponse> {
    let (system, version) = Build::of(&headers).map(Build::parts).unzip();
    let token = secret::<32>();
    let token_hash = hash(&token);
    let account = app
        .run(move |app| {
            let db = app.conn();
            let mut codes = app.codes.lock().unwrap();
            let valid = codes.get(&request.code).is_some_and(|code| {
                code.expires_at > app.now() && code.challenge == s256(&request.code_verifier)
            });
            let code = valid.then(|| codes.remove(&request.code)).flatten();
            let Some(code) = code else {
                return Ok(None);
            };
            let account = auth::account_of(app, &db, &code.session)?;
            if let Some(account) = &account {
                let name = request.device.as_deref().and_then(plain_name);
                let name = name.or_else(|| plain_name(&code.device));
                db.execute(
                    "INSERT INTO device (sign_in_id, name, token_sha256, created_at, last_used_at,
                                         app_system, app_version, session_sha256)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)",
                    params![
                        account.sign_in,
                        name.unwrap_or_else(|| "Computer".into()),
                        token_hash,
                        app.now(),
                        system,
                        version,
                        code.session
                    ],
                )?;
            }
            Ok(account)
        })
        .await?
        .ok_or(Error::Refused(
            Code::Unauthorized,
            "Invalid connect code or verifier",
        ))?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Token {
            token,
            account_id: account.public_id,
            email: account.email,
        }),
    ))
}

fn token_hash(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").map(hash)
}

/// The device whose token it is, and no other.
async fn disconnect(State(app): State<App>, headers: HeaderMap) -> Result<StatusCode> {
    let token = token_hash(&headers);
    let gone = app
        .db(move |db| Ok(db.execute("DELETE FROM device WHERE token_sha256 = ?", [token])?))
        .await?;
    if gone == 0 {
        return refuse(Code::Unauthorized, "Invalid device token");
    }
    Ok(StatusCode::NO_CONTENT)
}

pub struct DeviceAccount(pub Account);

impl FromRequestParts<App> for DeviceAccount {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        if let Some(token) = token_hash(&parts.headers)
            && let Some(account) = authenticate(app, token, Build::of(&parts.headers)).await?
        {
            return Ok(Self(account));
        }
        refuse(Code::Unauthorized, "Invalid device token")
    }
}

/// What an app says of itself at each call: `PaperShot-App: macos 0.3.0`.
pub struct Build {
    system: String,
    pub version: String,
}

impl Build {
    fn of(headers: &HeaderMap) -> Option<Self> {
        let (system, version) = headers
            .get("papershot-app")?
            .to_str()
            .ok()?
            .split_once(' ')?;
        let plain = |text: &str| {
            text.len() <= 32
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        };
        let build = Self {
            system: system.into(),
            version: version.into(),
        };
        (plain(system) && plain(version) && build.number().is_some()).then_some(build)
    }

    fn parts(self) -> (String, String) {
        (self.system, self.version)
    }

    /// From the columns `app_system` and `app_version`.
    pub fn from_row(row: &Row) -> rusqlite::Result<Option<Self>> {
        let system: Option<String> = row.get("app_system")?;
        let version: Option<String> = row.get("app_version")?;
        Ok(system
            .zip(version)
            .map(|(system, version)| Self { system, version }))
    }

    /// A test version ends with -…: it counts as the release of its number.
    fn number(&self) -> Option<[u32; 3]> {
        client::number(self.version.split('-').next()?)
    }

    /// None: there is no download for its system.
    pub fn is_old(&self, offered: &[Download]) -> Option<bool> {
        Some(self.number() < Some(self.offered(offered)?.version))
    }

    fn newer<'a>(&self, offered: &'a [Download]) -> Option<&'a Download> {
        let own = self.offered(offered);
        own.filter(|own| self.number() < Some(own.version))
    }

    /// None as well while the files for its system differ in version: the processor is not known.
    fn offered<'a>(&self, offered: &'a [Download]) -> Option<&'a Download> {
        let mut systems = System::ALL.into_iter();
        let system = systems.find(|system| system.name() == self.system)?;
        let files = client::files(offered, system);
        let first = files.first()?.1?;
        let same =
            |file: &Option<&Download>| file.is_some_and(|file| file.version == first.version);
        files.iter().all(|(_, file)| same(file)).then_some(first)
    }
}

async fn authenticate(app: &App, token: String, build: Option<Build>) -> Result<Option<Account>> {
    let now = app.now();
    let account = app
        .db(move |db| {
            let (system, version) = build.map(Build::parts).unzip();
            let found = db
                .prepare_cached(
                    &format!(
                        "SELECT {}, d.id AS device,
                                d.last_used_at <= ?3 OR d.app_system IS NOT ?4 OR d.app_version IS NOT ?5 AS news
                         FROM device d JOIN sign_in w ON w.id = d.sign_in_id JOIN account a ON a.id = w.account_id
                         WHERE d.token_sha256 = ?1 AND d.created_at > ?2",
                        Account::COLUMNS
                    ),
                )?
                .query_row(
                    params![token, now - LIFETIME, now - LAST_USED_MS, system, version],
                    |row| {
                        let (device, news): (i64, bool) = (row.get("device")?, row.get("news")?);
                        Ok((Account::from_row(row)?, device, news))
                    },
                )
                .optional()?;
            let Some((account, device, news)) = found else {
                return Ok(None);
            };
            if news {
                db.execute(
                    "UPDATE device SET last_used_at = ?, app_system = ?, app_version = ? WHERE id = ?",
                    params![now, system, version, device],
                )?;
            }
            Ok(Some(account))
        })
        .await?;
    Ok(account.filter(|account| app.config.auth.admits(&account.email)))
}

pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: i64,
    pub build: Option<Build>,
    /// Connected by the browser that asks: the code went from it to an app on its own computer.
    pub here: bool,
}

impl Device {
    /// None: not known, or the name says it: that of an app that sends none.
    pub fn system(&self) -> Option<&'static str> {
        let build = self.build.as_ref()?;
        let system = System::ALL
            .into_iter()
            .find(|own| own.name() == build.system)?;
        (!self.name.ends_with(system.title())).then_some(system.title())
    }

    pub fn newer<'a>(&self, offered: &'a [Download]) -> Option<&'a Download> {
        self.build.as_ref()?.newer(offered)
    }

    pub fn ends_soon(&self, now: &i64) -> Option<i64> {
        let end = self.created_at + LIFETIME;
        (end - now < ENDS_SOON).then_some(end)
    }
}

/// The one of this session first, then by the last use.
pub async fn list(app: &App, account: i64, session: Option<String>) -> Result<Vec<Device>> {
    let oldest = app.now() - LIFETIME;
    app.db(move |db| {
        Ok(db
            .prepare_cached(
                "SELECT id, name, created_at, last_used_at, app_system, app_version,
                    ifnull(session_sha256 = ?3, 0) AS here
             FROM device
             WHERE sign_in_id IN (SELECT id FROM sign_in WHERE account_id = ?1) AND created_at > ?2
             ORDER BY here DESC, last_used_at DESC, id DESC",
            )?
            .query_map(params![account, oldest, session], |row| {
                Ok(Device {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    last_used_at: row.get(3)?,
                    build: Build::from_row(row)?,
                    here: row.get("here")?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    })
    .await
}

pub async fn revoke(app: &App, account: i64, device: i64) -> Result<()> {
    app.db(move |db| {
        Ok(db.execute(
            "DELETE FROM device
             WHERE id = ? AND sign_in_id IN (SELECT id FROM sign_in WHERE account_id = ?)",
            [device, account],
        )?)
    })
    .await?;
    Ok(())
}
