//! Sign-in against a local OpenID provider, over HTTP, with the cookies of an https deployment.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::{RawForm, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use getrandom::SysRng;
use openidconnect::core::{CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey};
use openidconnect::reqwest::{Client, RequestBuilder, Response, redirect::Policy};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use rsa::PrivateKey;
use rsa::pkcs1::{EncodeRsaPrivateKey, LineEnding};
use rsa::rand_core::UnwrapErr;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use crate::app::{App, DAY, system_clock};
use crate::auth::{Reason, start_session};
use crate::config::Config;
use crate::router;

const BASE: &str = "https://shot.example.com";
const PAGE: &str = "/devices";

#[derive(Default)]
struct Issued {
    challenge: String,
    claims: Value,
    forged: bool,
    used: HashSet<String>,
}

#[derive(Clone)]
struct Provider {
    issuer: String,
    issued: Arc<Mutex<Issued>>,
}

fn key() -> CoreRsaPrivateSigningKey {
    static PEM: LazyLock<String> = LazyLock::new(|| {
        let key = PrivateKey::new(&mut UnwrapErr(SysRng), 2048).unwrap();
        key.to_pkcs1_pem(LineEnding::LF).unwrap().to_string()
    });
    CoreRsaPrivateSigningKey::from_pem(&PEM, Some(JsonWebKeyId::new("k".into()))).unwrap()
}

impl Provider {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Self {
            issuer: format!("http://{}", listener.local_addr().unwrap()),
            issued: Arc::default(),
        };
        let issuer = provider.issuer.clone();
        let metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/keys"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        });
        let keys = json!({ "keys": [key().as_verification_key()] });
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async { Json(metadata) }),
            )
            .route("/keys", get(move || async { Json(keys) }))
            .route("/token", post(token))
            .with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        provider
    }
}

async fn token(
    State(provider): State<Provider>,
    RawForm(form): RawForm,
) -> Result<Json<Value>, StatusCode> {
    let form: HashMap<_, _> = form_urlencoded::parse(&form).into_owned().collect();
    let mut issued = provider.issued.lock().unwrap();
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
    if challenge != issued.challenge || !issued.used.insert(form["code"].clone()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let encode = |value: &Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
    let signed = format!(
        "{}.{}",
        encode(&json!({"alg": "RS256", "kid": "k"})),
        encode(&issued.claims)
    );
    let mut signature = key()
        .sign(
            &CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
            signed.as_bytes(),
        )
        .unwrap();
    signature[0] ^= u8::from(issued.forged);
    let signature = BASE64_URL_SAFE_NO_PAD.encode(signature);
    Ok(Json(json!({
        "access_token": "unused",
        "token_type": "Bearer",
        "id_token": format!("{signed}.{signature}"),
    })))
}

struct Server {
    app: App,
    address: String,
    provider: Provider,
    clock: Arc<AtomicI64>,
    _data: tempfile::TempDir,
}

impl Server {
    async fn start(settings: &[(&str, &str)]) -> Self {
        let provider = Provider::start().await;
        let data = tempfile::tempdir().unwrap();
        let path = data.path().to_str().unwrap();
        let mut source: HashMap<String, String> = [
            ("PAPERSHOT_BASE_URL", "https://Shot.example.com:443/"),
            ("PAPERSHOT_DATA", path),
            ("PAPERSHOT_RESERVE_GB", "0"),
            ("PAPERSHOT_DOMAINS", "example.com"),
            ("PAPERSHOT_OIDC_ISSUER", &provider.issuer),
            ("PAPERSHOT_OIDC_CLIENT_ID", "papershot"),
            ("PAPERSHOT_OIDC_CLIENT_SECRET", "secret"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
        for (name, value) in settings {
            source.insert((*name).into(), (*value).into());
        }
        let clock = Arc::new(AtomicI64::new(system_clock()));
        let time = clock.clone();
        let app = App::open(Config::read(source).unwrap(), move || {
            time.load(Ordering::Relaxed)
        })
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let service = router(&app);
        tokio::spawn(async move { axum::serve(listener, service).await });
        Self {
            app,
            address,
            provider,
            clock,
            _data: data,
        }
    }

    fn pass(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }

    fn browser(&self) -> Browser<'_> {
        Browser {
            server: self,
            http: Client::builder().redirect(Policy::none()).build().unwrap(),
            cookies: HashMap::new(),
        }
    }

    async fn signed_in(&self, email: &str) -> Browser<'_> {
        let mut browser = self.browser();
        let session = start_session(&self.app, "i", email.into(), email.into(), PAGE).await;
        browser.keep_cookies(session.unwrap().headers());
        browser
    }

    async fn add_media(&self, owner: &str, id: &'static str) {
        let (owner, now) = (owner.to_owned(), self.app.now());
        let folder = self.app.config.data.join("media").join(&id[..2]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(id), "1").unwrap();
        self.app
            .db(move |db| {
                Ok(db.execute(
                    "INSERT INTO media (public_id, account_id, file_name, content_type, size_bytes,
                                        created_at, received_at, uploaded_at, expires_at, sha256)
                     SELECT ?1, account_id, ?1 || '.png', 'image/png', 1, ?2, ?2, ?2, ?3, ''
                     FROM sign_in WHERE email = ?4",
                    (id, now, now + DAY, owner),
                )?)
            })
            .await
            .unwrap();
    }

    async fn sql(&self, sql: &'static str) {
        let change = move |db: &rusqlite::Connection| Ok(db.execute(sql, [])?);
        self.app.db(change).await.unwrap();
    }

    async fn expiry(&self, id: &'static str) -> Option<i64> {
        use rusqlite::OptionalExtension;
        let sql = "SELECT expires_at FROM media WHERE public_id = ?";
        let find = move |db: &rusqlite::Connection| {
            Ok(db.query_row(sql, [id], |row| row.get(0)).optional()?)
        };
        self.app.db(find).await.unwrap()
    }
}

struct Browser<'a> {
    server: &'a Server,
    http: Client,
    cookies: HashMap<String, String>,
}

impl Browser<'_> {
    async fn send(&mut self, request: RequestBuilder) -> Response {
        let cookies: Vec<_> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let request = request.header("cookie", cookies.join("; "));
        let response = request.send().await.unwrap();
        self.keep_cookies(response.headers());
        response
    }

    fn keep_cookies(&mut self, headers: &HeaderMap) {
        for cookie in headers.get_all("set-cookie") {
            let cookie = cookie.to_str().unwrap();
            for flag in [
                "__Host-",
                "; Path=/;",
                "; HttpOnly",
                "; Secure",
                "; SameSite=Lax",
            ] {
                assert!(cookie.contains(flag), "{flag} in {cookie}");
            }
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            self.cookies.insert(name.into(), value.into());
        }
    }

    async fn get(&mut self, path: &str) -> Response {
        let request = self.http.get(format!("{}{path}", self.server.address));
        self.send(request).await
    }

    async fn post(&mut self, path: &str, origin: Option<&str>, form: &[(&str, &str)]) -> Response {
        let mut request = self.http.post(format!("{}{path}", self.server.address));
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        self.send(request.form(form)).await
    }

    async fn leave(&mut self, changes: Value) -> String {
        let response = self.get(&format!("/auth/login?next={PAGE}")).await;
        let query = location(&response);
        let query = query.split_once('?').unwrap().1;
        let query: HashMap<_, _> = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["redirect_uri"], format!("{BASE}/auth/callback"));
        let now = system_clock() / 1000;
        let mut claims = json!({
            "iss": self.server.provider.issuer,
            "aud": "papershot",
            "iat": now,
            "exp": now + 3600,
            "nonce": query["nonce"],
            "email_verified": true,
            "name": "Ann",
        });
        for (name, value) in changes.as_object().unwrap() {
            claims[name] = value.clone();
        }
        let mut issued = self.server.provider.issued.lock().unwrap();
        issued.challenge = query["code_challenge"].clone();
        issued.claims = claims;
        issued.used.clear();
        format!("/auth/callback?code=one&state={}", query["state"])
    }

    async fn sign_in(&mut self, claims: Value) -> (u16, String) {
        let callback = self.leave(claims).await;
        let response = self.get(&callback).await;
        (response.status().as_u16(), location(&response))
    }

    /// What an app gets that this browser connects.
    async fn connected(&mut self) -> Value {
        let verifier = "v".repeat(43);
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let form = [
            ("port", "4000"),
            ("state", "abc"),
            ("challenge", &*challenge),
            ("device", "Mac"),
        ];
        let target = location(&self.post("/connect", Some(BASE), &form).await);
        let code = target.split("code=").nth(1).unwrap();
        let code = code.split('&').next().unwrap();
        let answer = Client::new()
            .post(format!("{}/api/1/token", self.server.address))
            .header("content-type", "application/json")
            .body(json!({"code": code, "codeVerifier": verifier}).to_string())
            .send();
        let answer = answer.await.unwrap().text().await.unwrap();
        serde_json::from_str(&answer).unwrap()
    }

    async fn is_signed_in(&mut self) -> bool {
        self.get(PAGE).await.status() == 200
    }
}

fn location(response: &Response) -> String {
    let location = response.headers().get("location");
    location.map_or(String::new(), |value| value.to_str().unwrap().into())
}

fn ann() -> Value {
    json!({"sub": "1", "email": "Ann@Example.com"})
}

fn with(name: &str, value: Value) -> Value {
    let mut claims = ann();
    claims[name] = value;
    claims
}

#[tokio::test]
async fn sign_in_admits_only_confirmed_accounts_of_the_listed_domains() {
    let server = Server::start(&[
        ("PAPERSHOT_DOMAINS", "example.com,team.test"),
        ("PAPERSHOT_EMAILS", "guest@example.org"),
    ])
    .await;
    let past = system_clock() / 1000 - 60;
    for (case, claims, status) in [
        ("wrong audience", with("aud", json!("other")), 502),
        ("wrong issuer", with("iss", json!("https://evil.test")), 502),
        ("wrong nonce", with("nonce", json!("other")), 502),
        ("expired", with("exp", json!(past)), 502),
        ("unverified", with("email_verified", json!(false)), 403),
        ("foreign", with("email", json!("ann@example.org")), 403),
        ("suffix", with("email", json!("a@badteam.test")), 403),
    ] {
        let mut browser = server.browser();
        assert_eq!(browser.sign_in(claims).await.0, status, "{case}");
        assert!(!browser.is_signed_in().await, "{case}");
    }

    let mut browser = server.browser();
    let callback = browser.leave(ann()).await;
    server.provider.issued.lock().unwrap().forged = true;
    assert_eq!(browser.get(&callback).await.status(), 502, "forged");
    server.provider.issued.lock().unwrap().forged = false;

    assert_eq!(browser.sign_in(ann()).await, (303, PAGE.into()));
    assert!(browser.is_signed_in().await);
    let guest = json!({"sub": "2", "email": "guest@example.org"});
    assert_eq!(server.browser().sign_in(guest).await, (303, PAGE.into()));
}

#[tokio::test]
async fn a_refused_address_is_shown_to_administrators_for_a_day_or_until_it_gets_in() {
    let server = Server::start(&[("PAPERSHOT_ADMINS", "bob@example.com")]).await;
    let shown = async || {
        let mut bob = server.signed_in("bob@example.com").await;
        let page = bob.get("/admin/people").await.text().await.unwrap();
        ["guest@example.org", "ann@example.com"].map(|email| page.contains(email))
    };
    let guest = json!({"sub": "2", "email": "guest@example.org"});
    let unconfirmed = with("email_verified", json!(false));
    for claims in [guest.clone(), guest, unconfirmed] {
        assert_eq!(server.browser().sign_in(claims).await.0, 403);
    }
    assert_eq!(shown().await, [true, true]);
    let reasons = crate::auth::refusals(&server.app).clone();
    let reasons: Vec<_> = reasons.iter().map(|refusal| refusal.reason).collect();
    assert_eq!(reasons, [Reason::Unconfirmed, Reason::Unlisted]);

    crate::auth::refusals(&server.app)[0].at += 1;
    server.pass(DAY);
    crate::jobs::sweep(&server.app).unwrap();
    let left = server.app.refusals.lock().unwrap().len();
    assert_eq!(left, 1);
    server.browser().sign_in(ann()).await;
    assert!(server.app.refusals.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_callback_works_once_and_only_in_the_browser_that_started_it() {
    let server = Server::start(&[]).await;
    let mut browser = server.browser();
    let callback = browser.leave(ann()).await;
    let started = browser.cookies.clone();

    assert_eq!(server.browser().get(&callback).await.status(), 400);
    let other_state = "/auth/callback?code=one&state=other";
    assert_eq!(browser.get(other_state).await.status(), 400);
    browser.cookies = started.clone();
    assert_eq!(browser.get(&callback).await.status(), 303);
    assert_eq!(browser.get(&callback).await.status(), 400, "replayed");
    browser.cookies = started;
    assert_eq!(browser.get(&callback).await.status(), 502, "code reused");

    let callback = browser.leave(ann()).await;
    let cancelled = callback.replace("code=one", "error=access_denied");
    let response = browser.get(&cancelled).await;
    assert_eq!(response.status(), 403);
    let page = response.text().await.unwrap();
    assert!(page.contains("/auth/login?next=%2Fdevices"));
    assert!(!browser.is_signed_in().await);

    let callback = browser.leave(ann()).await;
    server.pass(10 * 60 * 1000);
    assert_eq!(browser.get(&callback).await.status(), 400, "too late");
}

/// What the apps have in their links.
async fn public_id(server: &Server, email: &str) -> String {
    let (select, email) = (
        "SELECT a.public_id FROM sign_in w JOIN account a ON a.id = w.account_id WHERE w.email = ?",
        email.to_owned(),
    );
    let id = move |db: &rusqlite::Connection| Ok(db.query_row(select, [email], |row| row.get(0))?);
    server.app.db(id).await.unwrap()
}

#[tokio::test]
async fn an_account_follows_the_person_not_the_address() {
    let server = Server::start(&[]).await;
    let mut browser = server.browser();
    browser.sign_in(ann()).await;
    server.add_media("ann@example.com", "annsfile").await;
    let id = public_id(&server, "ann@example.com").await;
    browser
        .sign_in(with("email", json!("ann.new@example.com")))
        .await;
    assert_eq!(public_id(&server, "ann.new@example.com").await, id);
    let page = browser.get("/library").await.text().await.unwrap();
    assert!(page.contains("annsfile") && page.contains("ann.new@example.com"));

    let successor = json!({"sub": "2", "email": "ann@example.com"});
    browser.sign_in(successor).await;
    assert_ne!(public_id(&server, "ann@example.com").await, id);
    let page = browser.get("/library").await.text().await.unwrap();
    assert!(!page.contains("annsfile"));

    // Another sign-in service can give the same number to somebody else, with the address of Ann or not.
    server
        .sql("UPDATE sign_in SET issuer = 'https://before.example.com'")
        .await;
    browser
        .sign_in(with("email", json!("ann.new@example.com")))
        .await;
    let page = browser.get("/library").await.text().await.unwrap();
    assert!(!page.contains("annsfile"));
}

#[tokio::test]
async fn two_ways_lead_to_one_library_and_one_that_loses_access_does_not_end_the_other() {
    let lists = [
        ("PAPERSHOT_DOMAINS", "example.com,example.org"),
        ("PAPERSHOT_ADMINS", "ann@example.org"),
    ];
    let server = Server::start(&lists).await;
    let mut first = server.signed_in("ann@example.com").await;
    server.add_media("ann@example.com", "annsfile").await;
    // No page does this yet.
    server
        .sql(
            "INSERT INTO sign_in (account_id, issuer, sub, email, created_at, signed_in_at)
             SELECT account_id, 'i', 'ann@example.org', 'ann@example.org', 0, 0 FROM sign_in",
        )
        .await;
    server.pass(1);
    let mut second = server.signed_in("ann@example.org").await;
    let mut accounts = Vec::new();
    let mut tokens = Vec::new();
    for (way, email) in [
        (&mut first, "ann@example.com"),
        (&mut second, "ann@example.org"),
    ] {
        let page = way.get("/library").await.text().await.unwrap();
        assert!(page.contains("annsfile") && page.contains(email));
        // An administrator by the address of the way in use.
        assert_eq!(page.contains("href=\"/admin\""), email == "ann@example.org");
        let answer = way.connected().await;
        assert_eq!(answer["email"], email);
        accounts.push(answer["accountId"].clone());
        tokens.push(answer["token"].as_str().unwrap().to_owned());
    }
    assert!(accounts[0] == accounts[1] && accounts[0].as_str().unwrap().len() == 32);
    let page = second.get("/admin/people").await.text().await.unwrap();
    assert!(page.contains("ann@example.org</a>") && !page.contains("ann@example.com</a>"));

    server
        .sql("UPDATE sign_in SET email = 'ann@left.test' WHERE email = 'ann@example.com'")
        .await;
    assert!(!first.is_signed_in().await && second.is_signed_in().await);
    let list = |token: &String| {
        let http = Client::new().get(format!("{}/api/1/media", server.address));
        http.bearer_auth(token).send()
    };
    assert_eq!(list(&tokens[0]).await.unwrap().status(), 401);
    let files = list(&tokens[1]).await.unwrap();
    assert!(files.text().await.unwrap().contains("annsfile"));

    second.post("/devices/sign-out", Some(BASE), &[]).await;
    assert_eq!(list(&tokens[1]).await.unwrap().status(), 401);
}

#[tokio::test]
async fn sessions_end_by_sign_out_and_by_time() {
    let server = Server::start(&[]).await;
    let mut browser = server.signed_in("ann@example.com").await;
    let cookies = browser.cookies.clone();
    browser.post("/auth/logout", Some(BASE), &[]).await;
    browser.cookies = cookies;
    assert!(!browser.is_signed_in().await);

    let mut browser = server.signed_in("ann@example.com").await;
    server.pass(30 * DAY - 1);
    assert!(browser.is_signed_in().await);
    server.pass(1);
    assert!(!browser.is_signed_in().await);
}

#[tokio::test]
async fn changes_need_the_own_origin_and_the_own_file() {
    let server = Server::start(&[]).await;
    let mut bob = server.signed_in("bob@example.com").await;
    let mut ann = server.signed_in("ann@example.com").await;
    for id in ["mine1", "mine2", "mine3"] {
        server.add_media("ann@example.com", id).await;
    }
    server.add_media("bob@example.com", "bobs").await;

    let delete = "/library/delete";
    for origin in [None, Some("null"), Some("https://evil.example.com")] {
        let response = ann.post(delete, origin, &[("id", "mine1")]).await;
        assert_eq!(response.status(), 403);
    }
    assert!(server.expiry("mine1").await.is_some());

    let ids = ["mine1", "absent", "bobs", "../x", "mine2"].map(|id| ("id", id));
    let response = ann.post(delete, Some(BASE), &ids).await;
    assert_eq!(response.status(), 303);
    assert_eq!(server.expiry("mine1").await, None);
    assert_eq!(server.expiry("mine2").await, None);
    assert!(server.expiry("bobs").await.is_some());

    let before = server.expiry("mine3").await;
    let year = [("days", "365")];
    let foreign = bob.post("/library/mine3/expiry", Some(BASE), &year).await;
    let absent = bob.post("/library/absent/expiry", Some(BASE), &year).await;
    assert_eq!(foreign.status(), absent.status());
    assert_eq!(server.expiry("mine3").await, before);

    let mine = "/library/mine3/expiry";
    let year_from_now = Some(server.app.now() + 365 * DAY);
    ann.post(mine, Some(BASE), &year).await;
    assert_eq!(server.expiry("mine3").await, year_from_now);
    for days in ["366", "0", ""] {
        let response = ann.post(mine, Some(BASE), &[("days", days)]).await;
        assert_eq!(response.status(), 400, "{days:?}");
    }
    assert_eq!(server.expiry("mine3").await, year_from_now);
    server.pass(365 * DAY);
    let mut ann = server.signed_in("ann@example.com").await;
    ann.post(mine, Some(BASE), &year).await;
    assert_eq!(server.expiry("mine3").await, year_from_now, "expired");
}

#[tokio::test]
async fn a_device_connects_once_and_until_revoked_or_expired() {
    let server = Server::start(&[]).await;
    let mut ann = server.signed_in("ann@example.com").await;
    let mut bob = server.signed_in("bob@example.com").await;
    let verifier = "v".repeat(43);
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let form = [
        ("port", "4000"),
        ("state", "abc"),
        ("challenge", challenge.as_str()),
        ("device", "Mac"),
    ];
    let http = Client::new();
    let exchange = |code: String, verifier: String| {
        http.post(format!("{}/api/1/token", server.address))
            .header("content-type", "application/json")
            .body(json!({"code": code, "codeVerifier": verifier}).to_string())
            .send()
    };
    let create = |token: &str| {
        http.post(format!("{}/api/1/media", server.address))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(
                json!({"fileName": "a.png", "contentType": "image/png", "sizeBytes": 9})
                    .to_string(),
            )
            .send()
    };
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let target = location(&ann.post("/connect", Some(BASE), &form).await);
        let code = target.strip_prefix("http://127.0.0.1:4000/?code=").unwrap();
        let code = code.strip_suffix("&state=abc").unwrap().to_owned();
        let wrong = exchange(code.clone(), "w".repeat(43)).await.unwrap();
        assert_eq!(wrong.status(), 401);
        let answer = exchange(code.clone(), verifier.clone()).await.unwrap();
        let answer: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
        assert_eq!(answer["email"], "ann@example.com");
        assert_eq!(
            answer["accountId"],
            public_id(&server, "ann@example.com").await
        );
        tokens.push(answer["token"].as_str().unwrap().to_owned());
        let again = exchange(code, verifier.clone()).await.unwrap();
        assert_eq!(again.status(), 401);
    }
    let target = location(&ann.post("/connect", Some(BASE), &form).await);
    let code = target.split(['=', '&']).nth(1).unwrap().to_owned();
    server.pass(60 * 1000);
    let late = exchange(code, verifier.clone()).await.unwrap();
    assert_eq!(late.status(), 401);

    let revoke = "/devices/1/revoke";
    bob.post(revoke, Some(BASE), &[]).await;
    assert_eq!(create(&tokens[0]).await.unwrap().status(), 200);
    ann.post(revoke, Some(BASE), &[]).await;
    assert_eq!(create(&tokens[0]).await.unwrap().status(), 401);
    server.pass(90 * DAY - 2 * 60 * 1000);
    assert_eq!(create(&tokens[1]).await.unwrap().status(), 200);
    server.pass(60 * 1000);
    assert_eq!(create(&tokens[1]).await.unwrap().status(), 401);
}

#[tokio::test]
async fn the_name_of_a_computer_is_cut_and_escaped_and_its_token_removes_only_it() {
    let server = Server::start(&[]).await;
    let mut ann = server.signed_in("ann@example.com").await;
    let mut other = server.signed_in("ann@example.com").await;
    let verifier = "v".repeat(43);
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let form = [
        ("port", "4000"),
        ("state", "abc"),
        ("challenge", challenge.as_str()),
        ("device", "PaperShot for macOS"),
    ];
    let long = format!("<b>\u{202e}\n{}", "x".repeat(100));
    let mut tokens = Vec::new();
    for name in [json!(long), json!(" \n"), Value::Null] {
        let target = location(&ann.post("/connect", Some(BASE), &form).await);
        let code = target.split(['=', '&']).nth(1).unwrap();
        let answer = Client::new()
            .post(format!("{}/api/1/token", server.address))
            .header("content-type", "application/json")
            .body(json!({"code": code, "codeVerifier": verifier, "device": name}).to_string());
        let answer = answer.send().await.unwrap().text().await.unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        tokens.push(answer["token"].as_str().unwrap().to_owned());
    }
    let shown = format!("<b>&#60;b&#62;{}</b>", "x".repeat(61));
    let page = ann.get(PAGE).await.text().await.unwrap();
    assert!(page.contains(&shown), "{page}");
    assert_eq!(page.matches("<b>PaperShot for macOS</b>").count(), 2);
    assert_eq!(page.matches(">This computer<").count(), 3);
    let elsewhere = other.get(PAGE).await.text().await.unwrap();
    assert!(elsewhere.contains(&shown) && !elsewhere.contains(">This computer<"));

    let leave = |token: &str| {
        Client::new()
            .delete(format!("{}/api/1/device", server.address))
            .bearer_auth(token)
            .send()
    };
    for (token, status) in [("unknown", 401), (&tokens[0], 204), (&tokens[0], 401)] {
        assert_eq!(leave(token).await.unwrap().status(), status);
    }
    let page = ann.get(PAGE).await.text().await.unwrap();
    assert!(!page.contains(&shown));
    assert_eq!(page.matches("<b>PaperShot for macOS</b>").count(), 2);
}

#[tokio::test]
async fn a_code_dies_with_the_session_it_was_given_to() {
    let server = Server::start(&[("PAPERSHOT_ADMINS", "bob@example.com")]).await;
    let mut bob = server.signed_in("bob@example.com").await;
    let verifier = "v".repeat(43);
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let form = [
        ("port", "4000"),
        ("state", "abc"),
        ("challenge", challenge.as_str()),
        ("device", "Mac"),
    ];
    for path in ["/auth/logout", "/admin/people/2/sign-out"] {
        let mut ann = server.signed_in("ann@example.com").await;
        let target = location(&ann.post("/connect", Some(BASE), &form).await);
        let code = target.split(['=', '&']).nth(1).unwrap().to_owned();
        let who = if path == "/auth/logout" {
            &mut ann
        } else {
            &mut bob
        };
        assert_eq!(who.post(path, Some(BASE), &[]).await.status(), 303);
        let late = Client::new()
            .post(format!("{}/api/1/token", server.address))
            .header("content-type", "application/json")
            .body(json!({"code": code, "codeVerifier": verifier}).to_string());
        assert_eq!(late.send().await.unwrap().status(), 401, "{path}");
        assert!(!ann.is_signed_in().await);
    }
    assert!(bob.is_signed_in().await);
}

#[tokio::test]
async fn private_links_open_only_after_sign_in() {
    let server = Server::start(&[("PAPERSHOT_LINKS", "signed-in")]).await;
    let mut ann = server.signed_in("ann@example.com").await;
    for path in ["/m/x", "/f/x", "/f/x/poster"] {
        let response = server.browser().get(path).await;
        assert!(location(&response).starts_with("/auth/login?next="));
        assert_eq!(ann.get(path).await.status(), 404);
    }
}

fn problems(settings: &[(&str, &str)]) -> Vec<String> {
    let source = settings
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
    Config::read(source.collect()).err().unwrap_or_default()
}

#[test]
fn unsafe_sign_in_settings_refuse_to_start() {
    let google = [
        ("PAPERSHOT_DATA", "/data"),
        ("PAPERSHOT_OIDC_CLIENT_ID", "id"),
        ("PAPERSHOT_OIDC_CLIENT_SECRET", "secret"),
        ("PAPERSHOT_BASE_URL", BASE),
    ];
    let with = |more: &[(&'static str, &'static str)]| problems(&[&google, more].concat());
    assert_eq!(with(&[("PAPERSHOT_DOMAINS", "example.com")]), [""; 0]);
    assert!(with(&[("PAPERSHOT_DOMAINS", "*")])[0].contains("PAPERSHOT_DOMAINS"));
    assert!(with(&[])[0].contains("nobody may sign in"));
    let development = [("PAPERSHOT_DEV_SIGN_IN", "on")];
    assert!(with(&development)[0].contains("PAPERSHOT_DEV_SIGN_IN"));
    let local = [
        ("PAPERSHOT_DEV_SIGN_IN", "on"),
        ("PAPERSHOT_BASE_URL", "http://localhost:9124"),
    ];
    assert_eq!(with(&local), [""; 0]);
    let domain = ("PAPERSHOT_DOMAINS", "example.com");
    // Nobody would notice a misspelt administrator before they are needed.
    let stranger = with(&[
        domain,
        ("PAPERSHOT_ADMINS", "ann@example.com,bob@example.org"),
    ]);
    assert!(stranger[0].contains("bob@example.org") && stranger.len() == 1);
    for wrong in [
        "@example.com",
        "ann@@example.com",
        "ann@example.com>",
        "<ann@example.com",
    ] {
        let problems = with(&[domain, ("PAPERSHOT_ADMINS", wrong)]);
        assert!(problems[0].contains("is not an address"), "{wrong}");
    }
    for wrong in ["http://two.example.org", "https://two.example.org/x", "two"] {
        let problems = with(&[domain, ("PAPERSHOT_RESERVE_URLS", wrong)]);
        assert!(problems[0].contains("PAPERSHOT_RESERVE_URLS"), "{wrong}");
    }
    for wrong in ["-1", "0.001", "1 GB", "none"] {
        let problems = with(&[domain, ("PAPERSHOT_SPACE_LIMIT_GB", wrong)]);
        assert!(problems[0].contains("or 0 for no limit"), "{wrong}");
    }
    let elsewhere = with(&[domain, ("PAPERSHOT_LINK_URL", "https://two.example.org")]);
    assert!(elsewhere[0].contains("PAPERSHOT_LINK_URL"));
}

#[test]
fn google_accounts_of_a_domain_must_be_managed_by_it() {
    let source = [
        ("PAPERSHOT_DATA", "/data"),
        ("PAPERSHOT_BASE_URL", BASE),
        ("PAPERSHOT_OIDC_CLIENT_ID", "id"),
        ("PAPERSHOT_OIDC_CLIENT_SECRET", "secret"),
        ("PAPERSHOT_DOMAINS", "example.com"),
        ("PAPERSHOT_EMAILS", "guest@example.net"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let config = Config::read(source.into()).unwrap().auth;
    let refuses = |email, workspace| config.refuses(email, true, workspace);
    assert_eq!(refuses("ann@example.com", Some("example.com")), None);
    let unmanaged = Some(Reason::Unmanaged);
    assert_eq!(refuses("ann@example.com", None), unmanaged);
    assert_eq!(refuses("ann@example.com", Some("example.org")), unmanaged);
    assert_eq!(refuses("guest@example.net", None), None);
}

#[tokio::test]
async fn under_a_reserve_address_sign_in_forms_and_links_are_its_own() {
    let reserve = "https://two.example.org";
    let list = "https://Two.example.org:443/, https://three.example.net";
    let server = Server::start(&[("PAPERSHOT_RESERVE_URLS", list)]).await;
    let mut ann = server.signed_in("ann@example.com").await;
    server.add_media("ann@example.com", "mine").await;
    for (host, own) in [
        ("two.example.org", reserve),
        ("shot.example.com", BASE),
        ("stranger.example.com", BASE),
    ] {
        let login = ann.http.get(format!("{}/auth/login", server.address));
        let login = location(&ann.send(login.header("host", host)).await);
        let back: String = form_urlencoded::byte_serialize(own.as_bytes()).collect();
        assert!(login.contains(&format!("redirect_uri={back}%2Fauth%2Fcallback")));

        let page = ann.http.get(format!("{}/library", server.address));
        let page = ann.send(page.header("host", host)).await.text().await;
        assert!(page.unwrap().contains(&format!("{own}/m/mine")));

        for origin in [BASE, reserve, "https://three.example.net"] {
            let form = ann.http.post(format!("{}/library/delete", server.address));
            let form = form.header("host", host).header("origin", origin);
            let status = ann.send(form.form(&[("id", "absent")])).await.status();
            assert_eq!(status == 303, origin == own, "{origin} at {host}");
        }
    }
}
