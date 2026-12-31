use axum::extract::{FromRequestParts, Query, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header, request::Parts};
use axum::middleware::Next;
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Router, middleware};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreErrorResponseType,
    CoreGenderClaim, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm,
    CoreProviderMetadata, CoreRevocableToken, CoreRevocationErrorResponse,
    CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, AuthorizationCode, Client, ClientId, ClientSecret, CsrfToken,
    EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet, IdTokenFields, IssuerUrl,
    Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, StandardErrorResponse,
    StandardTokenResponse, TokenResponse, reqwest,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::app::{App, DAY, hex, secret};
use crate::config::Env;
use crate::devices;
use crate::error::{Error, Result};
use crate::pages;
use crate::telemetry::{self, Event};

const GOOGLE: &str = "https://accounts.google.com";
const LOGIN_SECONDS: i64 = 10 * 60;
pub const SESSION_DAYS: i64 = 30;
pub const SIGNED_OUT_EVERYWHERE: &str = "/auth/signed-out?everywhere";
const REFUSALS: usize = 20;
const ADDRESS_LENGTH: usize = 254;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    Unconfirmed,
    Unlisted,
    /// On a domain of the list, but not an account of its Google Workspace.
    Unmanaged,
}

/// Its address is told to the administrators only: never written to the log or to the disk.
#[derive(Clone)]
pub struct Refusal {
    /// None: missing, or longer than an address can be.
    pub email: Option<String>,
    pub reason: Reason,
    pub at: i64,
}

impl Refusal {
    pub fn who(&self) -> &str {
        let email = self.email.as_deref();
        email.unwrap_or("Account without a valid email address")
    }
}

pub type Refusals = Mutex<Vec<Refusal>>;

/// Of the last day, the latest first.
pub fn refusals(app: &App) -> MutexGuard<'_, Vec<Refusal>> {
    let mut refusals = app.refusals.lock().unwrap_or_else(PoisonError::into_inner);
    let oldest = app.now() - DAY;
    refusals.retain(|refusal| refusal.at > oldest);
    refusals
}

pub struct Config {
    provider: Option<Provider>,
    domains: Vec<String>,
    emails: Vec<String>,
    admins: Vec<String>,
    pub links_need_sign_in: bool,
}

struct Provider {
    issuer: IssuerUrl,
    client_id: ClientId,
    client_secret: ClientSecret,
}

impl Config {
    pub fn read(env: &mut Env) -> Self {
        let domains = env.list("PAPERSHOT_DOMAINS");
        let emails = env.list("PAPERSHOT_EMAILS");
        if domains.iter().any(|domain| domain.contains(['@', '*'])) {
            env.problem("PAPERSHOT_DOMAINS must be domains: example.com,example.org".into());
        }
        if emails.iter().any(|email| !email.contains('@')) {
            env.problem(
                "PAPERSHOT_EMAILS must be addresses: ann@example.com,bob@example.com".into(),
            );
        }
        let provider = if env.choice("PAPERSHOT_DEV_SIGN_IN", ["off", "on"]) == "on" {
            let base_url = env.var("PAPERSHOT_BASE_URL").unwrap_or_default();
            if !base_url.starts_with("http://") {
                env.problem(
                    "PAPERSHOT_DEV_SIGN_IN lets everyone in: only for http://localhost".into(),
                );
            }
            None
        } else {
            if domains.is_empty() && emails.is_empty() {
                env.problem("nobody may sign in: set PAPERSHOT_DOMAINS or PAPERSHOT_EMAILS".into());
            }
            let issuer = env.var("PAPERSHOT_OIDC_ISSUER").unwrap_or(GOOGLE.into());
            let client_id = ClientId::new(env.required("PAPERSHOT_OIDC_CLIENT_ID"));
            let client_secret = ClientSecret::new(env.required("PAPERSHOT_OIDC_CLIENT_SECRET"));
            match IssuerUrl::new(issuer) {
                Ok(issuer) => Some(Provider {
                    issuer,
                    client_id,
                    client_secret,
                }),
                Err(error) => {
                    env.problem(format!("PAPERSHOT_OIDC_ISSUER: {error}"));
                    None
                }
            }
        };
        let config = Self {
            provider,
            domains,
            emails,
            admins: env.list("PAPERSHOT_ADMINS"),
            links_need_sign_in: env.choice("PAPERSHOT_LINKS", ["public", "signed-in"])
                == "signed-in",
        };
        for admin in &config.admins {
            if !is_address(admin) {
                env.problem(format!("PAPERSHOT_ADMINS: {admin:?} is not an address"));
            } else if !config.admits(admin) {
                env.problem(format!(
                    "PAPERSHOT_ADMINS: {admin} is not an address that may sign in"
                ));
            }
        }
        config
    }

    /// Asked at every request, like `admits`.
    pub fn administers(&self, email: &str) -> bool {
        self.admits(email) && self.admins.iter().any(|item| item == email)
    }

    /// For the administrators: nothing secret.
    pub fn settings(&self) -> [(&'static str, &'static str, String); 5] {
        let issuer = self.provider.as_ref().map(|provider| &provider.issuer);
        let links = if self.links_need_sign_in {
            "Signed-in users only"
        } else {
            "Anyone with the link"
        };
        [
            (
                "Allowed domains",
                "PAPERSHOT_DOMAINS",
                self.domains.join(", "),
            ),
            ("Allowed emails", "PAPERSHOT_EMAILS", self.emails.join(", ")),
            ("Administrators", "PAPERSHOT_ADMINS", self.admins.join(", ")),
            (
                "Sign-in provider",
                "PAPERSHOT_OIDC_ISSUER",
                issuer.map_or("None (development sign-in enabled)".into(), |url| {
                    url.to_string()
                }),
            ),
            ("Link access", "PAPERSHOT_LINKS", links.into()),
        ]
    }

    pub fn who(&self) -> String {
        if self.provider.is_none() {
            return "Everyone (PAPERSHOT_DEV_SIGN_IN is on)".into();
        }
        let domains = self.domains.join(" and ");
        let emails = self.emails.join(", ");
        match (domains.is_empty(), emails.is_empty()) {
            (false, false) => format!("Anyone at {domains}, plus {emails}"),
            (false, true) => format!("Anyone at {domains}"),
            _ => emails,
        }
    }

    /// Why the lists let the address in.
    pub fn why(&self, email: &str) -> Option<String> {
        if self.listed(email) {
            return Some("listed in PAPERSHOT_EMAILS".into());
        }
        let everybody = || match email.rsplit_once('@') {
            Some((_, domain)) if self.in_domain(email) => format!("anyone at {domain} is allowed"),
            _ => "everyone is allowed".into(),
        };
        self.admits(email).then(everybody)
    }

    /// Checked on every request too, so a narrower configuration takes effect at the restart.
    pub fn admits(&self, email: &str) -> bool {
        self.provider.is_none() || self.listed(email) || self.in_domain(email)
    }

    pub fn refuses(&self, email: &str, verified: bool, workspace: Option<&str>) -> Option<Reason> {
        if !verified {
            return Some(Reason::Unconfirmed);
        }
        if !self.admits(email) {
            return Some(Reason::Unlisted);
        }
        // A private Google account can be registered on a company address and outlive the mailbox;
        // only `hd` says that the company manages the account.
        let google = matches!(&self.provider, Some(provider) if provider.issuer.as_str() == GOOGLE);
        if google && !self.listed(email) {
            let managed = workspace.is_some_and(|workspace| {
                email.rsplit_once('@').map(|(_, domain)| domain) == Some(&workspace.to_lowercase())
            });
            return (!managed).then_some(Reason::Unmanaged);
        }
        None
    }

    fn listed(&self, email: &str) -> bool {
        self.emails.iter().any(|item| item == email)
    }

    fn in_domain(&self, email: &str) -> bool {
        email
            .rsplit_once('@')
            .is_some_and(|(_, domain)| self.domains.iter().any(|item| item == domain))
    }
}

fn is_address(text: &str) -> bool {
    let whole = |part: &str| part.split('.').all(|label| !label.is_empty());
    let host = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-');
    text.split_once('@').is_some_and(|(name, domain)| {
        whole(name)
            && !name.contains(['<', '>', '(', ')', '[', ']', '"', ':', ';', '\\'])
            && whole(domain)
            && domain.chars().all(host)
    })
}

#[derive(Clone, Debug)]
pub struct Account {
    pub id: i64,
    /// For the apps.
    pub public_id: String,
    /// The way the person came in, and its address: it decides on the access.
    pub sign_in: i64,
    pub email: String,
}

impl Account {
    /// For `sign_in w JOIN account a`.
    pub const COLUMNS: &str = "a.id, a.public_id, w.id AS sign_in, w.email";

    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            public_id: row.get("public_id")?,
            sign_in: row.get("sign_in")?,
            email: row.get("email")?,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Workspace {
    hd: Option<String>,
}
impl AdditionalClaims for Workspace {}

type Fields = IdTokenFields<
    Workspace,
    EmptyExtraTokenFields,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;
type OidcClient = Client<
    Workspace,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    StandardTokenResponse<Fields, CoreTokenType>,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

impl Provider {
    fn http() -> Result<reqwest::Client> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| Error::Internal("The sign-in client failed", describe(&error)))
    }

    // Not cached: people sign in once a month, and this way changed keys need no handling.
    async fn client(
        &self,
        base_url: &str,
        http: &reqwest::Client,
    ) -> std::result::Result<OidcClient, String> {
        let metadata = CoreProviderMetadata::discover_async(self.issuer.clone(), http)
            .await
            .map_err(|error| describe(&error))?;
        let redirect = RedirectUrl::new(format!("{base_url}/auth/callback"))
            .map_err(|error| error.to_string())?;
        Ok(OidcClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(redirect))
    }
}

fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text += &format!(": {cause}");
        source = cause.source();
    }
    text
}

#[derive(Deserialize, Serialize)]
struct Login {
    state: String,
    nonce: String,
    verifier: String,
    next: String,
    started: i64,
}

pub fn router(app: &App) -> Router<App> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .route("/auth/signed-out", get(signed_out))
        .layer(middleware::from_fn_with_state(app.clone(), same_origin))
}

#[derive(Deserialize)]
struct Destination {
    next: Option<String>,
}

fn local(next: Option<String>) -> String {
    next.filter(|next| {
        let path = next.split('?').next().unwrap_or_default();
        let pages = ["/library", "/devices", "/connect", "/admin"];
        pages.contains(&path)
            || ["/admin/", "/m/", "/f/"]
                .iter()
                .any(|prefix| next.starts_with(prefix))
    })
    .unwrap_or_else(|| "/library".into())
}

async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Destination>,
) -> Result<Response> {
    let next = local(query.next);
    let Some(provider) = &app.config.auth.provider else {
        let domain = app.config.auth.domains.first();
        let email = format!("developer@{}", domain.map_or("localhost", String::as_str));
        return start_session(&app, "development", "development".into(), email, &next).await;
    };
    let client = match provider
        .client(app.config.address(&headers), &Provider::http()?)
        .await
    {
        Ok(client) => client,
        Err(error) => return Ok(unavailable(&app, &error, &next)),
    };
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("email".into()))
        .add_scope(Scope::new("profile".into()))
        .add_prompt(CoreAuthPrompt::SelectAccount)
        .set_pkce_challenge(challenge)
        .url();
    let login = Login {
        state: state.into_secret(),
        nonce: nonce.secret().clone(),
        verifier: verifier.into_secret(),
        next,
        started: app.now(),
    };
    let value = BASE64_URL_SAFE_NO_PAD.encode(serde_json::json!(login).to_string());
    Ok((
        AppendHeaders([set_cookie(&app, "login", &value, LOGIN_SECONDS), NO_STORE]),
        Redirect::to(url.as_str()),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Callback>,
) -> Result<Response> {
    let mut response = finish(&app, &headers, query).await?;
    response
        .headers_mut()
        .append(header::SET_COOKIE, set_cookie(&app, "login", "", 0).1);
    Ok(response)
}

async fn finish(app: &App, headers: &HeaderMap, query: Callback) -> Result<Response> {
    let login = cookie(app, headers, "login")
        .and_then(|value| BASE64_URL_SAFE_NO_PAD.decode(value).ok())
        .and_then(|json| serde_json::from_slice::<Login>(&json).ok())
        .filter(|login| {
            query.state.as_ref() == Some(&login.state)
                && app.now() < login.started + LOGIN_SECONDS * 1000
        });
    let (Some(login), Some(provider)) = (login, &app.config.auth.provider) else {
        return Ok(pages::message(
            app,
            StatusCode::BAD_REQUEST,
            "Sign-in expired",
            "This sign-in was already used, took too long, or was started in another browser.",
            ("Sign In", "/library"),
        ));
    };
    let Some(code) = query.code.filter(|_| query.error.is_none()) else {
        let error = query.error.unwrap_or_default();
        if error != "access_denied" {
            return Ok(unavailable(
                app,
                &format!("provider answered {error:?}"),
                &login.next,
            ));
        }
        return Ok(pages::message(
            app,
            StatusCode::FORBIDDEN,
            "Sign-in canceled",
            "You are not signed in.",
            ("Try Again", &login_path(&login.next)),
        ));
    };

    let http = Provider::http()?;
    let client = match provider.client(app.config.address(headers), &http).await {
        Ok(client) => client,
        Err(error) => return Ok(unavailable(app, &error, &login.next)),
    };
    let request = match client.exchange_code(AuthorizationCode::new(code)) {
        Ok(request) => request.set_pkce_verifier(PkceCodeVerifier::new(login.verifier)),
        Err(error) => return Ok(unavailable(app, &describe(&error), &login.next)),
    };
    let tokens = match request.request_async(&http).await {
        Ok(tokens) => tokens,
        Err(error) => return Ok(unavailable(app, &describe(&error), &login.next)),
    };
    let Some(id_token) = tokens.id_token() else {
        return Ok(unavailable(
            app,
            "the provider sent no ID token",
            &login.next,
        ));
    };
    let claims = match id_token.claims(&client.id_token_verifier(), &Nonce::new(login.nonce)) {
        Ok(claims) => claims,
        Err(error) => return Ok(unavailable(app, &describe(&error), &login.next)),
    };

    let email = claims
        .email()
        .map(|email| email.to_lowercase())
        .unwrap_or_default();
    let verified = claims.email_verified() == Some(true);
    let workspace = claims.additional_claims().hd.as_deref();
    if let Some(reason) = app.config.auth.refuses(&email, verified, workspace) {
        println!(
            "WARN sign-in refused: address verified: {verified}, Google Workspace: {workspace:?}; \
             without a Workspace of the domain list the person in PAPERSHOT_EMAILS"
        );
        let refusal = Refusal {
            email: Some(email.clone())
                .filter(|email| !email.is_empty() && email.len() <= ADDRESS_LENGTH),
            reason,
            at: app.now(),
        };
        let mut refusals = refusals(app);
        refusals.retain(|other| other.email != refusal.email);
        refusals.insert(0, refusal);
        refusals.truncate(REFUSALS);
        let who = if email.is_empty() {
            "This account".into()
        } else {
            email
        };
        return Ok(pages::message(
            app,
            StatusCode::FORBIDDEN,
            "No access",
            &format!("{who} is not allowed to use {}.", app.config.name),
            ("Use Another Account", &login_path(&login.next)),
        ));
    }
    refusals(app).retain(|refusal| refusal.email.as_ref() != Some(&email));
    let issuer = provider.issuer.as_str();
    start_session(
        app,
        issuer,
        claims.subject().to_string(),
        email,
        &login.next,
    )
    .await
}

fn unavailable(app: &App, reason: &str, next: &str) -> Response {
    println!("WARN sign-in failed: {reason:?}");
    telemetry::count(Event::SignInFailed);
    pages::message(
        app,
        StatusCode::BAD_GATEWAY,
        "Sign-in failed",
        "The sign-in provider could not verify your identity.",
        ("Try Again", &login_path(next)),
    )
}

pub async fn start_session(
    app: &App,
    issuer: &str,
    sub: String,
    email: String,
    next: &str,
) -> Result<Response> {
    let token = secret::<32>();
    let (hash, now) = (hash(&token), app.now());
    let issuer = issuer.to_owned();
    app.db(move |db| {
        let step = db.unchecked_transaction()?;
        let known = step
            .query_row(
                "UPDATE sign_in SET email = ?3, signed_in_at = ?4 WHERE issuer = ?1 AND sub = ?2 RETURNING id",
                params![issuer, sub, email, now],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        // An equal email of another way joins nothing: whoever holds the address there would get the files.
        let sign_in = match known {
            Some(sign_in) => sign_in,
            None => {
                step.execute("INSERT INTO account (created_at) VALUES (?)", [now])?;
                step.execute(
                    "INSERT INTO sign_in (account_id, issuer, sub, email, created_at, signed_in_at)
                     VALUES (last_insert_rowid(), ?1, ?2, ?3, ?4, ?4)",
                    params![issuer, sub, email, now],
                )?;
                step.last_insert_rowid()
            }
        };
        step.execute(
            "INSERT INTO session (token_sha256, sign_in_id, expires_at) VALUES (?, ?, ?)",
            params![hash, sign_in, now + SESSION_DAYS * DAY],
        )?;
        Ok(step.commit()?)
    })
    .await?;
    Ok((
        AppendHeaders([
            set_cookie(app, "session", &token, SESSION_DAYS * DAY / 1000),
            NO_STORE,
        ]),
        Redirect::to(next),
    )
        .into_response())
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    if let Some(token) = cookie(&app, &headers, "session") {
        let hash = hash(token);
        app.db(move |db| Ok(db.execute("DELETE FROM session WHERE token_sha256 = ?", [hash])?))
            .await?;
    }
    Ok((
        AppendHeaders([set_cookie(&app, "session", "", 0)]),
        Redirect::to("/auth/signed-out"),
    )
        .into_response())
}

async fn signed_out(State(app): State<App>, RawQuery(query): RawQuery) -> Response {
    let text = match query.as_deref() {
        Some("everywhere") => {
            "Signed out of all browsers and connected apps. Files and links stay."
        }
        _ => "Connected apps can still upload until you disconnect them in Devices.",
    };
    pages::message(
        &app,
        StatusCode::OK,
        "Signed out",
        text,
        ("Sign In", "/library"),
    )
}

pub async fn session(app: &App, headers: &HeaderMap) -> Result<Option<Account>> {
    let Some(token) = cookie(app, headers, "session") else {
        return Ok(None);
    };
    let hash = hash(token);
    app.run(move |app| account_of(app, &app.conn(), &hash))
        .await
}

/// The hash of the token in the cookie, valid or not.
pub fn session_hash(app: &App, headers: &HeaderMap) -> Option<String> {
    cookie(app, headers, "session").map(hash)
}

/// Whose session it is, while it lasts and the lists let the person in.
pub fn account_of(app: &App, db: &Connection, session: &str) -> Result<Option<Account>> {
    let account = db
        .prepare_cached(
            &format!(
                "SELECT {} FROM session s JOIN sign_in w ON w.id = s.sign_in_id JOIN account a ON a.id = w.account_id
                 WHERE s.token_sha256 = ? AND s.expires_at > ?",
                Account::COLUMNS
            ),
        )?
        .query_row(params![session, app.now()], Account::from_row)
        .optional()?;
    Ok(account.filter(|account| app.config.auth.admits(&account.email)))
}

pub struct Person(pub Account);

impl FromRequestParts<App> for Person {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &App,
    ) -> std::result::Result<Self, Response> {
        match session(app, &parts.headers).await {
            Ok(Some(account)) => Ok(Self(account)),
            Ok(None) if parts.method == Method::GET => Err(to_login(&parts.uri)),
            Ok(None) => Err(Redirect::to("/auth/login").into_response()),
            Err(error) => Err(error.into_response()),
        }
    }
}

fn login_path(next: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("next", next)
        .finish();
    format!("/auth/login?{query}")
}

pub fn to_login(uri: &Uri) -> Response {
    let next = uri
        .path_and_query()
        .map_or("/library", |path| path.as_str());
    ([NO_STORE], Redirect::to(&login_path(next))).into_response()
}

pub async fn links(State(app): State<App>, request: Request, next: Next) -> Result<Response> {
    if app.config.auth.links_need_sign_in && session(&app, request.headers()).await?.is_none() {
        return Ok(to_login(request.uri()));
    }
    Ok(next.run(request).await)
}

/// SameSite cookies still travel from sibling subdomains, so the Origin decides.
pub async fn same_origin(State(app): State<App>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN);
    let address = app.config.address(request.headers());
    if request.method() == Method::POST && origin.is_none_or(|origin| origin != address) {
        return pages::message(
            &app,
            StatusCode::FORBIDDEN,
            "Request refused",
            &format!("This page works only at {address}."),
            ("Open Library", "/library"),
        );
    }
    next.run(request).await
}

pub fn sweep(db: &Connection, now: i64) -> Result<()> {
    db.execute("DELETE FROM session WHERE expires_at <= ?", [now])?;
    db.execute(
        "DELETE FROM device WHERE created_at <= ?",
        [now - devices::LIFETIME],
    )?;
    Ok(())
}

pub fn hash(secret: &str) -> String {
    hex(&Sha256::digest(secret))
}

const NO_STORE: (header::HeaderName, HeaderValue) =
    (header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

fn cookie_name(app: &App, name: &str) -> String {
    let prefix = if app.config.base_url().starts_with("https:") {
        "__Host-"
    } else {
        ""
    };
    format!("{prefix}papershot-{name}")
}

fn cookie<'a>(app: &App, headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let name = cookie_name(app, name);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split("; "))
        .find_map(|pair| pair.strip_prefix(name.as_str())?.strip_prefix('='))
}

fn set_cookie(
    app: &App,
    name: &str,
    value: &str,
    seconds: i64,
) -> (header::HeaderName, HeaderValue) {
    let name = cookie_name(app, name);
    let secure = if name.starts_with("__Host-") {
        "; Secure"
    } else {
        ""
    };
    let cookie =
        format!("{name}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{secure}");
    (
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("cookie values are base64url"),
    )
}
