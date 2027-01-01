use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request};
use http_body_util::BodyExt;
use http_body_util::channel::Channel;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::app::{App, DAY, hex};
use crate::config::Config;
use crate::library::{self, Cursor, Order};
use crate::{jobs, router};

const MEDIA: &str = "/api/1/media";
const START: i64 = 1_798_718_400_000; // 2026-12-31T12:00:00Z
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nthe rest of a picture";

pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Answer {
    pub fn json(&self) -> Value {
        assert_eq!(self.status, 200, "{:?}", self.body);
        serde_json::from_slice(&self.body).unwrap()
    }

    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

/// A server on a temporary directory with its own clock; device token "owner" of account 1,
/// "other" of account 2.
pub struct Fixture {
    pub app: App,
    pub clock: Arc<AtomicI64>,
    pub dir: TempDir,
}

fn settings(dir: &TempDir) -> HashMap<String, String> {
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let client = dir.path().join("client").to_string_lossy().into_owned();
    [
        ("PAPERSHOT_BASE_URL", "https://shots.example.test"),
        ("PAPERSHOT_DATA", &data),
        ("PAPERSHOT_CLIENT", &client),
        ("PAPERSHOT_RESERVE_GB", "0"),
        ("PAPERSHOT_DOMAINS", "example.test"),
        ("PAPERSHOT_OIDC_CLIENT_ID", "id"),
        ("PAPERSHOT_OIDC_CLIENT_SECRET", "secret"),
    ]
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .into()
}

impl Fixture {
    pub fn new() -> Self {
        Self::with(&[])
    }

    fn with(extra: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(START));
        let mut settings = settings(&dir);
        for (name, value) in extra {
            settings.insert((*name).into(), (*value).into());
        }
        let app = open(settings, &clock);
        let token = |name: &str| hex(&Sha256::digest(name));
        app.conn()
            .execute_batch(&format!(
                "INSERT INTO account (id, public_id, created_at) VALUES (1, 'one', 0), (2, 'two', 0);
                 INSERT INTO sign_in (id, account_id, issuer, sub, email, created_at, signed_in_at)
                 VALUES (1, 1, 'i', 'a', 'a@example.test', 0, 0), (2, 2, 'i', 'b', 'b@example.test', 0, 0);
                 INSERT INTO device (id, sign_in_id, name, token_sha256, created_at, last_used_at)
                 VALUES (1, 1, 'A', '{}', {START}, {START}), (2, 2, 'B', '{}', {START}, {START});",
                token("owner"),
                token("other"),
            ))
            .unwrap();
        Self { app, clock, dir }
    }

    pub async fn send(&self, request: Request<Body>) -> Answer {
        let response = router(&self.app).oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        Answer {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: impl Into<Body>) -> Answer {
        self.call_as("owner", method, path, body).await
    }

    async fn call_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: impl Into<Body>,
    ) -> Answer {
        let request = Request::builder()
            .method(method)
            .uri(format!("{MEDIA}{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        self.send(request.body(body.into()).unwrap()).await
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Answer {
        let mut request = Request::builder().uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn create(&self, content_type: &str, size: usize) -> String {
        let body =
            json!({"fileName": "x \"1\" é.png", "contentType": content_type, "sizeBytes": size});
        let answer = self.call(Method::POST, "", body.to_string()).await.json();
        assert_eq!(answer["chunkBytes"], 16 * 1024 * 1024);
        answer["publicId"].as_str().unwrap().to_owned()
    }

    async fn put(&self, id: &str, offset: usize, body: impl Into<Body>) -> Answer {
        let path = format!("/{id}/content?offset={offset}");
        self.call(Method::PUT, &path, body).await
    }

    async fn complete(&self, id: &str, bytes: &[u8]) -> Answer {
        let body = json!({"sha256": hex(&Sha256::digest(bytes))}).to_string();
        let path = format!("/{id}/complete");
        self.call(Method::POST, &path, body).await
    }

    async fn publish(&self) -> String {
        self.publish_file("image/png", PNG).await
    }

    async fn publish_file(&self, content_type: &str, bytes: &[u8]) -> String {
        let id = self.create(content_type, bytes.len()).await;
        assert_eq!(self.put(&id, 0, bytes.to_vec()).await.status, 200);
        assert_eq!(self.complete(&id, bytes).await.status, 200);
        id
    }

    async fn library(&self, token: &str, path: &str) -> Answer {
        let token = format!("Bearer {token}");
        let path = format!("{MEDIA}{path}");
        self.get(&path, &[("authorization", &token)]).await
    }

    async fn offset(&self, id: &str) -> Value {
        let answer = self.call(Method::GET, &format!("/{id}"), "").await;
        answer.json()["offset"].clone()
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.path().join("data/media").join(&id[..2]).join(id)
    }

    fn rows(&self, id: &str) -> i64 {
        let sql = "SELECT count(*) FROM media WHERE public_id = ?";
        self.app.conn().query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.app.conn().execute_batch(sql).unwrap();
    }

    fn pass(&self, ms: i64) {
        self.clock.fetch_add(ms, Relaxed);
    }

    async fn page(&self, account: i64, path: &str) -> Answer {
        let secret = format!("session{account}");
        let hash = hex(&Sha256::digest(&secret));
        let until = START + DAY;
        self.sql(&format!(
            "INSERT OR IGNORE INTO session VALUES ('{hash}', {account}, {until})"
        ));
        let cookie = format!("__Host-papershot-session={secret}");
        self.get(path, &[("cookie", &cookie)]).await
    }
}

fn open(settings: HashMap<String, String>, clock: &Arc<AtomicI64>) -> App {
    let config = Config::read(settings).unwrap();
    let clock = clock.clone();
    App::open(config, move || clock.load(Relaxed)).unwrap()
}

#[tokio::test]
async fn a_chunk_cut_in_the_middle_counts_and_the_upload_goes_on_to_a_published_file() {
    let server = Fixture::new();
    let id = server.create("image/png", PNG.len()).await;
    let (mut sender, cut) = Channel::new(1);
    sender.send_data(Bytes::from(&PNG[..10])).await.unwrap();
    sender.abort(std::io::Error::other("cut"));
    let cut = Body::new(cut);
    assert_eq!(server.put(&id, 0, cut).await.status, 400);
    assert_eq!(server.offset(&id).await, 10);
    assert_eq!(server.put(&id, 0, PNG).await.status, 409);
    assert_eq!(server.put(&id, 10, PNG).await.status, 413);
    let next = server.put(&id, 10, &PNG[10..]).await.json();
    assert_eq!(next, json!({"offset": PNG.len()}));
    assert_eq!(server.complete(&id, b"other").await.status, 412);

    let media = server.complete(&id, PNG).await.json();
    assert_eq!(media["url"], format!("https://shots.example.test/m/{id}"));
    assert_eq!(media["expiresAt"], START + 30 * DAY);
    assert_eq!(server.complete(&id, PNG).await.json(), media);
    assert_eq!(server.put(&id, PNG.len(), "").await.status, 409);
    assert_eq!(server.offset(&id).await, PNG.len());
    assert_eq!(fs::read(server.file(&id)).unwrap(), PNG);
}

#[tokio::test]
async fn only_the_allowed_types_and_sizes_are_stored_and_the_content_must_match() {
    let server = Fixture::new();
    let large = server.app.config.max_file_bytes + 1;
    let large = json!({"fileName": "x", "contentType": "image/png", "sizeBytes": large});
    let answer = server.call(Method::POST, "", large.to_string()).await;
    assert_eq!(answer.status, 413);
    let count = "SELECT COUNT(*) FROM media";
    let rows = server.app.conn().query_row(count, [], |row| row.get(0));
    assert_eq!(rows, Ok(0));
    let html = json!({"fileName": "x", "contentType": "text/html", "sizeBytes": 9});
    let html = server.call(Method::POST, "", html.to_string()).await;
    assert_eq!(html.status, 400);
    let id = server.create("video/mp4", PNG.len()).await;
    assert_eq!(server.complete(&id, PNG).await.status, 412);
    server.put(&id, 0, PNG).await;
    assert_eq!(server.complete(&id, PNG).await.status, 412);
    assert!(!server.file(&id).exists());
}

#[tokio::test]
async fn foreign_and_expired_items_are_not_found_but_the_owner_can_delete_an_expired_one() {
    let server = Fixture::new();
    let id = server.create("image/png", PNG.len()).await;
    let path = format!("/{id}");
    for method in [Method::GET, Method::DELETE] {
        let answer = server.call_as("other", method, &path, "").await;
        assert_eq!(answer.status, 404);
    }
    let chunk = format!("/{id}/content?offset=0");
    let answer = server.call_as("other", Method::PUT, &chunk, PNG).await;
    assert_eq!(answer.status, 404);
    server.pass(30 * DAY);
    assert_eq!(server.put(&id, 0, PNG).await.status, 404);
    assert_eq!(server.call(Method::DELETE, &path, "").await.status, 204);
    assert_eq!(server.call(Method::DELETE, &path, "").await.status, 404);
}

#[tokio::test]
async fn the_library_deletes_the_ticked_files_of_the_person_and_no_others() {
    let server = Fixture::new();
    let (first, kept, last) = (
        server.publish().await,
        server.publish().await,
        server.publish().await,
    );
    let foreign = server.publish().await;
    server.sql(&format!(
        "UPDATE media SET account_id = 2 WHERE public_id = '{foreign}'"
    ));
    let page = server.page(1, "/library").await;
    let page = String::from_utf8(page.body.to_vec()).unwrap();
    // The tick of a card carries the id of this card.
    let cards: Vec<_> = page.split("<li class=\"card\" ").skip(1).collect();
    assert_eq!(cards.len(), 3);
    for card in cards {
        let id = card.split("href=\"/m/").nth(1).unwrap();
        let id = id.split('"').next().unwrap();
        assert!(card.contains(&format!("form=\"delete\" name=\"id\" value=\"{id}\"")));
    }
    let request = Request::post("/library/delete")
        .header("cookie", "__Host-papershot-session=session1")
        .header("host", "shots.example.test")
        .header("origin", "https://shots.example.test")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("id={first}&id={foreign}&id={last}").into())
        .unwrap();
    assert_eq!(server.send(request).await.status, 303);
    let left = [&first, &kept, &last, &foreign].map(|id| server.rows(id));
    assert_eq!(left, [0, 1, 0, 1]);
}

#[tokio::test]
async fn an_open_library_hears_only_of_the_files_of_its_person_and_nothing_when_signed_out() {
    let server = Fixture::new();
    server.page(1, "/library").await;
    server.page(2, "/library").await;
    let version = |account: i64| {
        let sql = "SELECT public_id FROM account WHERE id = ?";
        let person = (server.app.conn()).query_row(sql, [account], |row| row.get::<_, String>(0));
        format!(
            "{}-{}",
            person.unwrap(),
            server.app.changes.version(account)
        )
    };
    let seen = |account| format!("/library/changes?seen={}", version(account));
    let (own, foreign) = (seen(1), seen(2));
    // The page of one person with the session of another, both without a change yet.
    let other = server.page(2, &own).await;
    assert_eq!((other.status, other.body), (200, version(2).into()));
    server.publish().await;
    let heard = server.page(1, &own).await;
    assert_eq!(heard.status, 200);
    assert_eq!(heard.body, version(1));
    let wait = Duration::from_millis(50);
    let other = tokio::time::timeout(wait, server.page(2, &foreign)).await;
    assert!(other.is_err());
    assert_eq!(server.get(&own, &[]).await.status, 303);
    // A stop of the server is not held up.
    server.app.changes.stop();
    assert_eq!(server.page(2, &foreign).await.status, 204);
}

#[tokio::test]
async fn pages_of_one_type_in_each_order_skip_and_repeat_nothing() {
    let server = Fixture::new();
    let mut ids = Vec::new();
    for (size, captured_at) in [(5, 10), (9, 30), (5, 20), (5, 20), (1, 40)] {
        server.pass(1);
        let id = server.publish().await;
        server.sql(&format!(
            "UPDATE media SET size_bytes = {size}, captured_at = {captured_at} WHERE public_id = '{id}'"
        ));
        ids.push(id);
    }
    server.publish_file("image/gif", b"GIF89a clip").await;
    let walk = |order| {
        let (mut found, mut before) = (Vec::new(), None::<Cursor>);
        loop {
            let (only, place) = (Some("image/png"), before.as_ref());
            let page = library::page(&server.app.conn(), 1, only, order, place, 1, START);
            let (items, next) = page.unwrap();
            found.extend(items.into_iter().map(|media| media.public_id));
            let Some(next) = next else { return found };
            let text = next.to_string();
            let other = [Order::Captured, Order::Updated, Order::Largest];
            let read = other.map(|other| Cursor::read(other, &text).is_some());
            assert_eq!(read.iter().filter(|read| **read).count(), 1);
            before = Cursor::read(order, &text);
            assert!(before.is_some());
        }
    };
    let (high, low) = if ids[2] > ids[3] { (2, 3) } else { (3, 2) };
    let named = |order: [usize; 5]| order.map(|at| ids[at].clone());
    assert_eq!(walk(Order::Largest), named([1, high, low, 0, 4]));
    assert_eq!(walk(Order::Captured), named([4, 1, high, low, 0]));
    assert_eq!(walk(Order::Updated), named([4, 3, 2, 1, 0]));
}

#[tokio::test]
async fn a_time_of_capture_that_cannot_be_is_the_time_of_the_upload() {
    let server = Fixture::new();
    for (told, kept) in [
        (json!(5), 5),
        (json!(0), START),
        (json!(START + 1), START),
        (json!(null), START),
    ] {
        let new = json!({"fileName": "a.png", "contentType": "image/png", "sizeBytes": PNG.len(), "capturedAt": told});
        let id = server.call(Method::POST, "", new.to_string()).await.json()["publicId"].clone();
        let id = id.as_str().unwrap();
        server.put(id, 0, PNG.to_vec()).await;
        assert_eq!(server.complete(id, PNG).await.status, 200);
        let item = &server.library("owner", "").await.json()["items"][0];
        let item = (&item["createdAt"], &item["capturedAt"]);
        assert_eq!(item, (&json!(START), &json!(kept)));
        server.call(Method::DELETE, &format!("/{id}"), "").await;
    }
}

#[tokio::test]
async fn a_page_names_its_assets_by_their_content() {
    let server = Fixture::new();
    let library = server.page(1, "/library").await;
    assert_eq!(library.header("cache-control"), "no-store");
    let mut texts = vec![String::from_utf8(library.body.to_vec()).unwrap()];
    for name in ["app.css", "app.js", "theme.js", "icon.svg"] {
        let bare = format!("/assets/{name}");
        assert_eq!(
            server.get(&bare, &[]).await.header("cache-control"),
            "no-cache"
        );
        let other = server.get(&format!("{bare}?v=0"), &[]).await;
        assert_eq!(other.header("cache-control"), "no-store");

        let start = format!("{bare}?v=");
        let hash = texts[0].split(&start).nth(1).unwrap();
        let hash = hash.split('"').next().unwrap();
        let named = server.get(&format!("{start}{hash}"), &[]).await;
        assert_eq!(hash, &hex(&Sha256::digest(&named.body))[..16]);
        assert_eq!(
            named.header("cache-control"),
            "public, max-age=31536000, immutable"
        );
        texts.push(String::from_utf8(named.body.to_vec()).unwrap());
    }
    // Neither the page nor the style sheet names a bare address.
    for text in texts {
        for named in text.split("/assets/").skip(1) {
            assert!(named.split(['"', ')']).next().unwrap().contains("?v="));
        }
    }
}

#[tokio::test]
async fn a_colleague_cannot_complete_an_upload_or_see_the_devices() {
    let server = Fixture::new();
    let id = server.create("image/png", PNG.len()).await;
    server.put(&id, 0, PNG).await;
    let hash = json!({"sha256": hex(&Sha256::digest(PNG))}).to_string();
    let path = format!("/{id}/complete");
    let answer = server.call_as("other", Method::POST, &path, hash).await;
    assert_eq!(answer.status, 404);
    assert_eq!(server.get(&format!("/f/{id}"), &[]).await.status, 404);

    let devices = server.page(2, "/devices").await;
    let devices = String::from_utf8(devices.body.to_vec()).unwrap();
    assert!(devices.contains("<b>B</b>") && !devices.contains("<b>A</b>"));
}

#[tokio::test]
async fn a_person_off_the_list_loses_the_session_and_the_devices_at_the_restart() {
    let mut server = Fixture::new();
    let access = async |server: &Fixture| {
        let page = server.page(1, "/library").await.status;
        let device = server.call(Method::GET, "/absent", "").await.status;
        (page, device)
    };
    assert_eq!(access(&server).await, (200, 404));
    let mut settings = settings(&server.dir);
    settings.insert("PAPERSHOT_DOMAINS".into(), "example.org".into());
    server.app = open(settings, &server.clock);
    assert_eq!(access(&server).await, (303, 401));
}

#[tokio::test]
async fn the_sweeper_removes_expired_and_abandoned_items_and_passes_by_busy_and_failing_ones() {
    let server = Fixture::new();
    let abandoned = server.create("image/png", 9).await;
    let busy = server.create("image/png", 9).await;
    let failing = server.create("image/png", 9).await;
    let published = server.publish().await;
    let expired = server.publish().await;
    let until = START + DAY / 24;
    server.sql(&format!(
        "UPDATE media SET expires_at = {until} WHERE public_id = '{expired}'"
    ));
    let obstacle = server.file(&failing).with_extension("part");
    fs::create_dir_all(&obstacle).unwrap();
    let ids = [&abandoned, &busy, &failing, &published, &expired];
    let sweep = || {
        let failed = jobs::sweep(&server.app).is_err();
        (failed, ids.map(|id| server.rows(id)))
    };

    server.pass(DAY / 24 - 1);
    let recent = server.create("image/png", 9).await;
    assert_eq!(sweep(), (false, [1, 1, 1, 1, 1]));
    server.pass(1);
    let lock = server.app.locks.lock(&busy).await;
    assert_eq!(sweep(), (true, [0, 1, 1, 1, 0]));
    drop(lock);
    fs::remove_dir(&obstacle).unwrap();
    assert_eq!(sweep(), (false, [0, 0, 0, 1, 0]));
    assert_eq!(server.rows(&recent), 1);
    assert!(!server.file(&expired).exists() && server.file(&published).exists());
}

#[tokio::test]
async fn public_paths_show_only_whole_live_files_and_one_404_for_the_rest() {
    let server = Fixture::new();
    let id = server.publish().await;
    let page = server.get(&format!("/m/{id}"), &[]).await;
    let text = String::from_utf8(page.body.to_vec()).unwrap();
    assert!(text.contains(&format!("content=\"https://shots.example.test/f/{id}\"")));
    assert!(!text.contains("x \"1\""), "the file name is not escaped");
    assert_eq!(page.header("cache-control"), "no-store");

    assert!(!text.contains(">Library<"));
    for (account, own) in [(1, true), (2, false)] {
        let page = server.page(account, &format!("/m/{id}")).await;
        let page = String::from_utf8(page.body.to_vec()).unwrap();
        let button = page.contains("href=\"/library\">Library<");
        assert_eq!((button, page.contains("/library")), (own, own));
    }

    let link = format!("/f/{id}?download");
    let part = server.get(&link, &[("range", "bytes=1-3")]).await;
    assert_eq!((part.status, &part.body[..]), (206, &PNG[1..4]));
    assert_eq!(part.header("content-type"), "image/png");
    assert_eq!(part.header("x-content-type-options"), "nosniff");
    assert_eq!(part.header("cache-control"), "private, no-cache");
    assert_eq!(
        part.header("content-disposition"),
        "attachment; filename=\"x _1_ _.png\"; filename*=UTF-8''x%20%221%22%20%C3%A9.png"
    );

    let unknown = server.get("/m/unknown", &[]).await;
    assert!(unknown.body.starts_with(b"<!doctype html>"));
    let gone = async |id: &str| {
        for path in [format!("/f/{id}"), format!("/m/{id}")] {
            let answer = server.get(&path, &[("range", "bytes=0-1")]).await;
            assert_eq!(answer.status, 404);
            assert_eq!(answer.body, unknown.body);
            assert_eq!(answer.header("cache-control"), "no-store");
        }
    };
    gone(&server.create("image/png", 9).await).await;
    let file = server.file(&id);
    fs::write(&file, &PNG[..3]).unwrap();
    gone(&id).await;
    assert_eq!(server.complete(&id, PNG).await.status, 500);
    fs::remove_file(&file).unwrap();
    gone(&id).await;
    fs::write(&file, PNG).unwrap();
    assert_eq!(server.get(&format!("/f/{id}"), &[]).await.status, 200);
    server.pass(30 * DAY);
    gone(&id).await;
}

#[tokio::test]
async fn only_listed_addresses_are_proved_and_only_devices_get_the_list() {
    use minisign_verify::{PublicKey, Signature};

    const MAIN: &str = "https://shots.example.test";
    const RESERVE: &str = "https://two.example.org";
    const NONCE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    let mut fixture = Fixture::new();
    let mut key = None;
    // The second time without the reserve: a stranger who bought it gets nothing any more.
    for list in [vec![MAIN, RESERVE], vec![MAIN]] {
        let mut settings = settings(&fixture.dir);
        settings.insert("PAPERSHOT_RESERVE_URLS".into(), list[1..].join(","));
        settings.insert(
            "PAPERSHOT_LINK_URL".into(),
            list.last().unwrap().to_string(),
        );
        fixture.app = App::open(Config::read(settings).unwrap(), || START).unwrap();
        for asked in [MAIN, RESERVE, "https://stranger.example.org"] {
            let path = format!("/api/server?address={asked}&nonce={NONCE}");
            for (token, known) in [("owner", true), ("stranger", false), ("", false)] {
                let token = format!("Bearer {token}");
                let answer = fixture.get(&path, &[("authorization", &token)]).await;
                let mut text = format!("papershot-server\n{NONCE}\n{asked}");
                if known {
                    text += &format!("\n{}", list.join("\n"));
                } else {
                    let said = String::from_utf8_lossy(&answer.body);
                    assert!(!said.contains("https://"), "{said}");
                }
                let answer = answer.json();
                assert_eq!(answer["addresses"].is_array(), known);
                assert_eq!(key.get_or_insert(answer["key"].clone()), &answer["key"]);
                let Some(proof) = answer["proof"].as_str() else {
                    assert!(!list.contains(&asked));
                    continue;
                };
                assert!(list.contains(&asked));
                let public = PublicKey::from_base64(answer["key"].as_str().unwrap()).unwrap();
                let proof = Signature::decode(proof).unwrap();
                public.verify(text.as_bytes(), &proof, true).unwrap();
            }
        }
        let id = fixture.publish().await;
        let link = fixture.complete(&id, PNG).await.json();
        assert_eq!(link["url"], format!("{}/m/{id}", list.last().unwrap()));
    }
    let short = format!("/api/server?address={MAIN}&nonce=A%0A");
    assert!(fixture.get(&short, &[]).await.json()["proof"].is_null());
    use std::os::unix::fs::PermissionsExt;
    let file = fixture.dir.path().join("data/server.key");
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn an_id_is_drawn_again_while_another_file_has_it_and_links_of_before_open() {
    let server = Fixture::new();
    let create = |ids: &[&str]| {
        let mut ids = ids.iter().map(|id| id.to_string());
        let new = json!({"fileName": "x", "contentType": "image/png", "sizeBytes": PNG.len()});
        let new = serde_json::from_value(new).unwrap();
        let id = server.app.create_upload(1, &new, || ids.next().unwrap());
        id.unwrap()
    };
    let old = create(&["-A_aaaaaaaaaaaaaaaaaaa"]);
    server.put(&old, 0, PNG).await;
    server.complete(&old, PNG).await;
    assert_eq!(create(&["Ab3dEf9h"]), "Ab3dEf9h");
    let next = create(&["Ab3dEf9h", "aB3DeF9H", "Zb3dEf9h"]);
    assert_eq!(next, "Zb3dEf9h");
    let file = server.get(&format!("/f/{old}"), &[]).await;
    assert_eq!(&file.body[..], PNG);

    let id = server.create("image/png", 9).await;
    assert!(id.len() == 8 && id.bytes().all(|c| c.is_ascii_alphanumeric()));
}

#[tokio::test]
async fn a_poster_is_seen_only_with_its_video_and_goes_with_it() {
    let server = Fixture::new();
    let png = |width: u8| {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x05".to_vec();
        png.push(width);
        png.extend(b"\0\0\x02\xd0\x08\x06\0\0\0crc!");
        png.extend(b"\0\0\0\x02IDAT..crc!\0\0\0\0IENDcrc!");
        png
    };
    let (png, wide) = (png(0), png(1));
    let mp4 = b"\0\0\0\x18ftypisom";
    let picture = server.create("image/png", PNG.len()).await;
    let poster = format!("/{picture}/poster");
    let refused = server.call(Method::PUT, &poster, png.clone()).await;
    assert_eq!(refused.status, 400);

    let id = server.create("video/mp4", mp4.len()).await;
    let path = format!("/{id}/poster");
    let link = format!("/f/{id}/poster");
    let foreign = server.call_as("other", Method::PUT, &path, png.clone());
    assert_eq!(foreign.await.status, 404);
    let long = [&png[..], b"<html>"].concat();
    for wrong in [&b"<html>"[..], &png[..png.len() - 1], &long, &wide] {
        let answer = server.call(Method::PUT, &path, wrong.to_vec()).await;
        assert_eq!(answer.status, 400);
    }
    let sent = server.call(Method::PUT, &path, png.clone()).await;
    assert_eq!(sent.status, 204);
    server.put(&id, 0, &mp4[..]).await;
    assert_eq!(server.get(&link, &[]).await.status, 404);
    assert_eq!(server.complete(&id, mp4).await.status, 200);
    let late = server.call(Method::PUT, &path, png.clone()).await;
    assert_eq!(late.status, 409);

    let shown = server.get(&link, &[]).await;
    assert_eq!((shown.status, &shown.body[..]), (200, &png[..]));
    assert_eq!(shown.header("content-type"), "image/png");
    // 1280 x 720, a restart mark and a stuffed 0xff in the pixels.
    let jpeg = b"\xff\xd8\xff\xe0\0\x04JF\xff\xc0\0\x08\x08\x02\xd0\x05\0\x03\xff\xda\0\x03\x01pi\xff\0x\xff\xd0el\xff\xd9";
    let other = server.create("video/mp4", mp4.len()).await;
    let path = format!("/{other}/poster");
    let mut wide = jpeg.to_vec();
    wide[18] = 1;
    let long = [&jpeg[..], b"<html>"].concat();
    for wrong in [
        &jpeg[..jpeg.len() - 1],
        &jpeg[..jpeg.len() - 2],
        &long,
        &wide,
    ] {
        let answer = server.call(Method::PUT, &path, wrong.to_vec()).await;
        assert_eq!(answer.status, 400);
    }
    let sent = server.call(Method::PUT, &path, &jpeg[..]).await;
    assert_eq!(sent.status, 204);
    server.put(&other, 0, &mp4[..]).await;
    server.complete(&other, mp4).await;
    let shown = server.get(&format!("/f/{other}/poster"), &[]).await;
    assert_eq!(shown.header("content-type"), "image/jpeg");

    let page = server.get(&format!("/m/{id}"), &[]).await;
    let page = String::from_utf8(page.body.to_vec()).unwrap();
    assert!(page.contains(&format!(
        "og:image\" content=\"https://shots.example.test{link}\""
    )));

    assert!(page.contains(&format!("poster=\"{link}\"")));
    let list = server.page(1, "/library").await;
    let list = String::from_utf8(list.body.to_vec()).unwrap();
    assert!(list.contains(&format!("<img src=\"{link}\"")));

    server.pass(30 * DAY);
    assert_eq!(server.get(&link, &[]).await.status, 404);
    jobs::sweep(&server.app).unwrap();
    assert!(!server.file(&id).with_extension("poster").exists());
}

fn fill(server: &Fixture, names: &[&str]) {
    let folder = server.dir.path().join("client");
    fs::create_dir_all(&folder).unwrap();
    for name in names {
        fs::write(folder.join(name), name).unwrap();
    }
}

#[tokio::test]
async fn only_the_files_of_the_app_leave_its_folder_and_its_manifests_are_never_kept() {
    let server = Fixture::new();
    let zip = "/updates/Shot-0.2.0-macos-universal.zip";
    assert_eq!(server.get(zip, &[]).await.status, 404);

    fill(&server, &["update-macos.json", "update-macos.json.minisig"]);
    fill(&server, &["Shot-0.2.0-macos-universal.zip", "a.build"]);
    fill(&server, &[".a.zip", "a b.zip"]);
    fs::create_dir(server.dir.path().join("client/folder.zip")).unwrap();
    fs::write(server.dir.path().join("a.json"), "outside").unwrap();
    for name in ["update-macos.json", "update-macos.json.minisig"] {
        let answer = server.get(&format!("/updates/{name}"), &[]).await;
        assert_eq!((answer.status, &answer.body[..]), (200, name.as_bytes()));
        assert_eq!(answer.header("cache-control"), "no-store");
    }
    fill(&server, &["Shot-0.2.0-linux-amd64.deb"]);
    let package = "/updates/Shot-0.2.0-linux-amd64.deb";
    assert_eq!(server.get(package, &[]).await.status, 200);
    let part = server.get(zip, &[("range", "bytes=0-3")]).await;
    assert_eq!((part.status, &part.body[..]), (206, &b"Shot"[..]));
    assert_eq!(part.header("cache-control"), "public, max-age=3600");

    let unknown = server.get("/nothing", &[]).await.body;
    for name in [
        "a.build",
        ".a.zip",
        "a%20b.zip",
        "folder.zip",
        "..%2fa.json",
        "%2e%2e%2fa.json",
        "b.zip",
        "",
    ] {
        let answer = server.get(&format!("/updates/{name}"), &[]).await;
        assert_eq!((answer.status, &answer.body), (404, &unknown), "{name}");
        assert_eq!(answer.header("cache-control"), "no-store");
    }
}

#[tokio::test]
async fn devices_offers_the_newest_of_each_file_and_says_what_is_missing() {
    let server = Fixture::new();
    let shown = async || {
        let page = server.page(1, "/devices").await;
        let page = String::from_utf8(page.body.to_vec()).unwrap();
        let links = page.split("href=\"/updates/").skip(1);
        let links = links.map(|rest| rest[..rest.find('"').unwrap()].to_owned());
        (
            links.collect::<Vec<_>>(),
            page.matches("Not on this server").count(),
        )
    };
    assert_eq!(shown().await, (vec![], 4));

    let mac = "Shot-0.10.0-macos-universal.zip";
    let arm = "Shot-0.10.0-linux-arm64.deb";
    fill(&server, &["Shot-0.9.0-macos-universal.zip", mac, arm]);
    fill(&server, &["Shot-0.11.0-macos-arm64.zip"]);
    fill(&server, &["Shot-0.12.0-rc1-macos-universal.zip"]);
    fill(&server, &["Shot-0.10.0-windows-x64.exe"]);
    assert_eq!(shown().await, (vec![mac.into(), arm.into()], 2));
    let answer = server.get(&format!("/updates/{arm}"), &[]).await;
    assert_eq!((answer.status, &answer.body[..]), (200, arm.as_bytes()));
    let kind = "application/vnd.debian.binary-package";
    assert_eq!(answer.header("content-type"), kind);

    // The reserve of the updates lies in the same folder, and does not know this server.
    let preset = "Shot-preset-0.9.0-macos-universal.zip";
    fill(&server, &[preset]);
    assert_eq!(shown().await, (vec![preset.into(), arm.into()], 2));

    // An app does not tell its processor.
    server.sql("UPDATE device SET app_system = 'linux', app_version = '0.9.0'");
    for (amd, old) in [("0.11.0", false), ("0.10.0", true)] {
        let folder = server.dir.path().join("client");
        let _ = fs::remove_file(folder.join("Shot-0.11.0-linux-amd64.deb"));
        fill(&server, &[&format!("Shot-{amd}-linux-amd64.deb")]);
        let page = server.page(1, "/devices").await;
        let page = String::from_utf8_lossy(&page.body).into_owned();
        assert_eq!(page.contains("Old version"), old, "{amd}");
    }
}

#[tokio::test]
async fn a_person_signs_out_everywhere_and_nobody_else() {
    let server = Fixture::new();
    server.page(2, "/library").await;
    let foreign = [
        ("cookie", "__Host-papershot-session=session2"),
        ("origin", "https://evil.test"),
    ];
    let refused = server.ask("POST", "/devices/sign-out", &foreign).await;
    assert_eq!(refused.status, 403);
    server.post_as(1, "/devices/sign-out").await;
    assert_eq!(server.page_of("session1").await.status, 303);
    assert_eq!(server.page_of("session2").await.status, 200);
    assert_eq!(server.call(Method::GET, "/absent", "").await.status, 401);
    let other = server.call_as("other", Method::GET, "/absent", "").await;
    assert_eq!(other.status, 404);
}

const SECTION: [(&str, &str); 10] = [
    ("GET", "/admin"),
    ("GET", "/admin/system"),
    ("GET", "/admin/people"),
    ("POST", "/admin/find"),
    ("POST", "/admin/files/1/delete"),
    ("GET", "/admin/people/2"),
    ("POST", "/admin/people/2/space"),
    ("POST", "/admin/people/2/sign-out"),
    ("POST", "/admin/people/2/delete-files"),
    ("POST", "/admin/people/2/devices/2/revoke"),
];

impl Fixture {
    async fn ask(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    fn count(&self, table: &str) -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        self.app.conn().query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    async fn page_of(&self, session: &str) -> Answer {
        let cookie = format!("__Host-papershot-session={session}");
        self.get("/library", &[("cookie", &cookie)]).await
    }

    /// The page that account 2 gets for what it looks for.
    async fn find(&self, what: &str) -> String {
        self.page(2, "/library").await;
        let what: String = form_urlencoded::byte_serialize(what.as_bytes()).collect();
        let request = Request::post("/admin/find")
            .header("cookie", "__Host-papershot-session=session2")
            .header("origin", "https://shots.example.test")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("what={what}").into());
        let answer = self.send(request.unwrap()).await;
        assert_eq!(answer.status, 200);
        String::from_utf8(answer.body.to_vec()).unwrap()
    }

    async fn post_as(&self, account: i64, path: &str) -> Answer {
        self.page(account, "/library").await;
        let cookie = format!("__Host-papershot-session=session{account}");
        let headers = [
            ("cookie", &*cookie),
            ("origin", "https://shots.example.test"),
        ];
        self.ask("POST", path, &headers).await
    }
}

#[tokio::test]
async fn the_section_of_administrators_is_an_unknown_page_to_everybody_else() {
    let named = Fixture::with(&[("PAPERSHOT_ADMINS", "A@Example.test")]);
    let unnamed = Fixture::new();
    for server in [&named, &unnamed] {
        for account in [1, 2] {
            server.page(account, "/library").await;
        }
    }
    let (first, second) = (
        "__Host-papershot-session=session1",
        "__Host-papershot-session=session2",
    );
    for (server, cookie) in [(&named, second), (&named, ""), (&unnamed, first)] {
        for (_, path) in SECTION {
            for method in ["GET", "HEAD", "POST", "DELETE", "OPTIONS"] {
                for origin in ["https://shots.example.test", "https://evil.test"] {
                    let headers = [
                        ("cookie", cookie),
                        ("origin", origin),
                        ("authorization", "Bearer owner"),
                    ];
                    let answer = server.ask(method, path, &headers).await;
                    let unknown = server.ask(method, "/nothing", &headers).await;
                    assert_eq!(answer.status, 404, "{method} {path}");
                    assert_eq!(answer.headers, unknown.headers, "{method} {path}");
                    assert_eq!(answer.body, unknown.body, "{method} {path}");
                }
            }
        }
    }
    let links = |answer: Answer| String::from_utf8_lossy(&answer.body).contains("\"/admin");
    assert!(!links(named.page(2, "/library").await));
    assert!(!links(unnamed.page(1, "/library").await));
    assert_eq!(named.count("device"), 2);

    assert!(links(named.page(1, "/library").await));
    for (method, path) in SECTION {
        let headers = [("cookie", first), ("origin", "https://evil.test")];
        let status = named.ask(method, path, &headers).await.status;
        assert_eq!(status, if method == "GET" { 200 } else { 403 }, "{path}");
    }
    named.sql("UPDATE sign_in SET email = 'c@example.test' WHERE id = 1");
    assert_eq!(named.page(1, "/admin").await.status, 404);
}

#[tokio::test]
async fn the_pages_of_administrators_show_no_link_and_no_name_of_a_file() {
    let server = Fixture::with(&[("PAPERSHOT_ADMINS", "b@example.test")]);
    let ids = [
        server.publish().await,
        server.publish().await,
        server.create("video/mp4", 5).await,
    ];
    fs::remove_file(server.file(&ids[1])).unwrap();
    let broken = server.get(&format!("/m/{}", ids[1]), &[]).await;
    assert_eq!(broken.status, 404);
    // Not a folder: the reason of the failure names its path in the log.
    fs::write(server.dir.path().join("client"), "").unwrap();
    server.page(2, "/devices").await;
    let folder = server.dir.path().to_string_lossy().into_owned();

    let link = format!("https://shots.example.test/m/{}", ids[0]);
    for (path, shown) in [
        ("/admin", "Find a file"),
        ("/admin/system", "folder of the app"),
        ("/admin/people", "a@example.test"),
        ("/admin/people/1", "a@example.test"),
        ("/admin/find", "a@example.test"),
    ] {
        let page = if path == "/admin/find" {
            server.find(&link).await
        } else {
            let page = server.page(2, path).await;
            assert_eq!(page.status, 200);
            String::from_utf8(page.body.to_vec()).unwrap()
        };
        assert!(page.contains(shown), "{path}");
        for hidden in ids
            .iter()
            .map(String::as_str)
            .chain([".png", "/m/", "/f/", "secret", &folder])
        {
            assert!(!page.contains(hidden), "{hidden} in {path}");
        }
    }
    let page = server.page(2, "/admin/system").await;
    assert!(String::from_utf8_lossy(&page.body).contains("missing or cut"));
}

#[tokio::test]
async fn only_the_exact_link_of_this_server_finds_a_file_and_only_that_file_is_deleted() {
    let server = Fixture::with(&[
        ("PAPERSHOT_ADMINS", "b@example.test"),
        ("PAPERSHOT_RESERVE_URLS", "https://two.example.org"),
    ]);
    let (id, kept) = (server.publish().await, server.publish().await);
    let unfinished = server.create("image/png", PNG.len()).await;
    let button = |page: &str| {
        let action = page.split("action=\"/admin/files/").nth(1)?;
        Some(format!("/admin/files/{}", action.split('"').next()?))
    };
    for link in [
        format!("https://evil.test/m/{id}"),
        format!("https://shots.example.test.evil.test/m/{id}"),
        format!("https://shots.example.test@evil.test/m/{id}"),
        format!("http://shots.example.test/m/{id}"),
        format!("shots.example.test/m/{id}"),
        format!("/m/{id}"),
        format!("https://shots.example.test/admin#{id}"),
        format!("https://shots.example.test/m/{}", &id[..7]),
        format!("https://shots.example.test/m/{id}x"),
        format!("https://shots.example.test/m/{unfinished}"),
        "https://shots.example.test/m/%".into(),
        id.clone(),
    ] {
        assert_eq!(button(&server.find(&link).await), None, "{link}");
    }
    let mut delete = None;
    for link in [
        format!(" https://shots.example.test/m/{id} "),
        format!("https://shots.example.test/f/{id}?download"),
        format!("https://two.example.org/m/{id}"),
    ] {
        delete = button(&server.find(&link).await);
        assert!(delete.is_some(), "{link}");
    }

    let delete = delete.unwrap();
    for deleted in [true, false] {
        let answer = server.post_as(2, &delete).await;
        let page = String::from_utf8_lossy(&answer.body);
        assert_eq!(page.contains("Deleted."), deleted);
        assert_eq!(page.contains("a@example.test"), deleted);
    }
    assert_eq!((server.rows(&id), server.rows(&kept)), (0, 1));
    assert_eq!(server.rows(&unfinished), 1);
    assert!(!server.file(&id).exists());
    assert_eq!(server.get(&format!("/f/{kept}"), &[]).await.body, PNG);
}

#[tokio::test]
async fn the_version_of_an_app_is_known_from_its_calls() {
    let server = Fixture::with(&[("PAPERSHOT_ADMINS", "b@example.test")]);
    fill(&server, &["Shot-0.10.0-macos-universal.zip"]);
    let shown = async || {
        let page = server.page(2, "/admin/people/1").await;
        let page = String::from_utf8(page.body.to_vec()).unwrap();
        let line = page.split("<b>A</b>").nth(1).unwrap();
        let line = line.split_once("<small>").unwrap().1;
        line.split(" · Connected").next().unwrap().to_owned()
    };
    for (app, expected) in [
        ("macos 0.9.0", "macOS · 0.9.0, newer download available"),
        ("macos 0.10.0", "macOS · 0.10.0"),
        ("macos <b>", "Version unknown"),
        ("", "Version unknown"),
    ] {
        let mut headers = vec![("authorization", "Bearer owner")];
        if !app.is_empty() {
            headers.push(("papershot-app", app));
        }
        server.get(&format!("{MEDIA}/absent"), &headers).await;
        assert_eq!(shown().await, expected, "{app}");
    }
}

#[tokio::test]
async fn an_administrator_deletes_all_files_of_one_person_and_signs_only_them_out() {
    let server = Fixture::with(&[("PAPERSHOT_ADMINS", "b@example.test")]);
    let published = server.publish().await;
    let part = server.create("image/png", PNG.len()).await;
    server.put(&part, 0, &PNG[..9]).await;
    let expired = server.publish().await;
    server.sql(&format!(
        "UPDATE media SET expires_at = 1 WHERE public_id = '{expired}'"
    ));
    let kept = server.publish().await;
    server.sql(&format!(
        "UPDATE media SET account_id = 2 WHERE public_id = '{kept}'"
    ));
    server.page(1, "/library").await;

    let answer = server.post_as(2, "/admin/people/1/delete-files").await;
    assert_eq!(answer.header("location"), "/admin/people/1");
    for id in [&published, &part, &expired] {
        assert_eq!(server.rows(id), 0);
        assert!(!server.file(id).exists());
        assert!(!server.file(id).with_extension("part").exists());
    }
    assert_eq!(server.get(&format!("/f/{kept}"), &[]).await.body, PNG);
    assert_eq!(server.count("device"), 2);

    // The device of somebody else under this person.
    server.post_as(2, "/admin/people/1/devices/2/revoke").await;
    assert_eq!(server.count("device"), 2);
    server.post_as(2, "/admin/people/1/sign-out").await;
    assert_eq!(server.page_of("session1").await.status, 303);
    assert_eq!(server.call(Method::POST, "", "{}").await.status, 401);
    assert_eq!(server.page_of("session2").await.status, 200);
    assert_eq!(server.count("device"), 1);
}

#[tokio::test]
async fn a_deletion_that_leaves_files_says_so_and_the_sweep_goes_on_with_it() {
    let server = Fixture::with(&[("PAPERSHOT_ADMINS", "b@example.test")]);
    let stuck = server.publish().await;
    let free = server.publish().await;
    let obstacle = server.file(&stuck).with_extension("poster");
    fs::create_dir(&obstacle).unwrap();

    let answer = server.post_as(2, "/admin/people/1/delete-files").await;
    assert_eq!(answer.status, 500);
    assert!(String::from_utf8_lossy(&answer.body).contains("1 could not be deleted"));
    assert_eq!((server.rows(&stuck), server.rows(&free)), (1, 0));
    // Its link has ended with the first try.
    let list = server.library("owner", "").await.json();
    assert_eq!(
        (&list["items"], &list["space"]["usedBytes"]),
        (&json!([]), &json!(0))
    );
    let library = server.page(1, "/library").await;
    assert!(!String::from_utf8_lossy(&library.body).contains(&stuck));

    fs::remove_dir(&obstacle).unwrap();
    jobs::sweep(&server.app).unwrap();
    assert_eq!(server.rows(&stuck), 0);
}

/// Transparent on the left, blue on the right.
fn picture(width: u32, height: u32) -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    let row = (0..width).flat_map(|x| {
        if x < width / 2 {
            [0; 4]
        } else {
            [0, 0, 255, 255]
        }
    });
    let pixels = row.collect::<Vec<u8>>().repeat(height as usize);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    file
}

/// Its size and the colours near the left and the right edge.
fn seen(jpeg: &[u8]) -> ((usize, usize), [u8; 3], [u8; 3]) {
    let mut decoder = zune_jpeg::JpegDecoder::new(std::io::Cursor::new(jpeg));
    let pixels = decoder.decode().unwrap();
    let size = decoder.output_dimensions().unwrap();
    // Rounded: the format is lossy.
    let at = |x: usize| [0, 1, 2].map(|part| pixels[x * 3 + part].saturating_add(8) / 16 * 16);
    (size, at(2), at(size.0 - 3))
}

#[tokio::test]
async fn a_device_lists_and_opens_only_the_live_published_files_of_its_person() {
    let server = Fixture::with(&[("PAPERSHOT_RESERVE_URLS", "https://two.example.org")]);
    let first = server.publish().await;
    server.pass(1);
    let clip = server.publish_file("image/gif", b"GIF89a clip").await;
    server.pass(1);
    let last = server.publish().await;
    let foreign = server.publish().await;
    let expired = server.publish().await;
    let unfinished = server.create("image/png", PNG.len()).await;
    server.sql(&format!(
        "UPDATE media SET account_id = 2 WHERE public_id = '{foreign}';
         UPDATE media SET expires_at = {START} WHERE public_id = '{expired}'"
    ));
    let page = server.library("owner", "?limit=2").await;
    assert_eq!(page.header("cache-control"), "no-store");
    let page = page.json();
    let item = |at: i64, id: &str, kind: &str, bytes: &[u8]| {
        json!({
            "publicId": id, "url": format!("https://shots.example.test/m/{id}"),
            "fileName": "x \"1\" é.png", "contentType": kind, "sizeBytes": bytes.len(),
            "sha256": hex(&Sha256::digest(bytes)), "createdAt": START + at, "capturedAt": START + at, "updatedAt": START + at,
            "expiresAt": START + at + 30 * DAY,
        })
    };
    let items = json!([
        item(2, &last, "image/png", PNG),
        item(1, &clip, "image/gif", b"GIF89a clip")
    ]);
    assert_eq!(page["items"], items);
    assert_eq!(page["serverNow"], START + 2);
    // The unfinished one holds its place.
    let sql = "SELECT sum(size_bytes) FROM media WHERE account_id = 1 AND expires_at > ?";
    let used: i64 = (server.app.conn())
        .query_row(sql, [START], |row| row.get(0))
        .unwrap();
    assert_eq!(page["space"], json!({"usedBytes": used, "limitBytes": GB}));
    let rest = server
        .library(
            "owner",
            &format!("?limit=2&before={}", page["next"].as_str().unwrap()),
        )
        .await
        .json();
    let oldest = item(0, &first, "image/png", PNG);
    assert_eq!(rest, json!({"serverNow": START + 2, "items": [oldest]}));

    let file = server.library("owner", &format!("/{last}/content")).await;
    assert_eq!((file.status, &file.body[..]), (200, PNG));
    let headers = [
        ("authorization", "Bearer owner"),
        ("host", "two.example.org"),
        ("range", "bytes=1-3"),
    ];
    let path = format!("{MEDIA}/{last}/content");
    let part = server.get(&path, &headers).await;
    assert_eq!((part.status, &part.body[..]), (206, &PNG[1..4]));
    let reserve = server.get(MEDIA, &headers[..2]).await;
    assert_eq!(reserve.json()["items"].as_array().unwrap().len(), 3);

    for kind in ["thumb", "content"] {
        for id in [&foreign, &expired, &unfinished, "unknown0"] {
            let answer = server.library("owner", &format!("/{id}/{kind}")).await;
            assert_eq!(answer.status, 404, "{kind}");
        }
        let answer = server.library("nobody", &format!("/{last}/{kind}")).await;
        assert_eq!(answer.status, 401);
    }
    assert_eq!(server.library("nobody", "").await.status, 401);
}

#[tokio::test]
async fn a_small_picture_is_made_once_for_its_owner_and_goes_with_the_file() {
    let server = Fixture::new();
    let (white, blue) = ([240; 3], [0, 0, 240]);
    let id = server.publish_file("image/png", &picture(1200, 700)).await;
    let path = format!("/{id}/thumb");
    let small = server.library("owner", &path).await;
    assert_eq!(small.header("content-type"), "image/jpeg");
    assert_eq!(seen(&small.body), ((512, 298), white, blue));
    let kept = server.file(&id).with_extension("thumb");
    assert_eq!(fs::read(&kept).unwrap(), small.body);
    fs::write(&kept, "kept").unwrap();
    assert_eq!(server.library("owner", &path).await.body, "kept");
    // Made already, it is still nobody else's.
    assert_eq!(server.library("other", &path).await.status, 404);

    let mut gif = Vec::new();
    let mut encoder = gif::Encoder::new(&mut gif, 100, 40, &[0, 0, 255, 255, 255, 255]).unwrap();
    let row = [[1; 50], [0; 50]].concat();
    let frame = gif::Frame::from_indexed_pixels(100, 40, row.repeat(40), None);
    encoder.write_frame(&frame).unwrap();
    drop(encoder);
    let clip = server.publish_file("image/gif", &gif).await;
    let small = server.library("owner", &format!("/{clip}/thumb")).await;
    assert_eq!(seen(&small.body), ((100, 40), white, blue));

    let mp4 = b"\0\0\0\x18ftypisom";
    let bare = server.publish_file("video/mp4", mp4).await;
    let small = server.library("owner", &format!("/{bare}/thumb")).await;
    assert_eq!(small.status, 404);
    let mut poster = Vec::new();
    let pixels = [[255; 3].repeat(320), [0, 0, 255].repeat(320)].concat();
    jpeg_encoder::Encoder::new(&mut poster, 90)
        .encode(&pixels.repeat(360), 640, 360, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let video = server.create("video/mp4", mp4.len()).await;
    server.put(&video, 0, &mp4[..]).await;
    let path = format!("/{video}/poster");
    let sent = server.call(Method::PUT, &path, poster).await;
    assert_eq!(sent.status, 204);
    server.complete(&video, mp4).await;
    let small = server.library("owner", &format!("/{video}/thumb")).await;
    assert_eq!(seen(&small.body), ((512, 288), white, blue));

    let gone = server.call(Method::DELETE, &format!("/{id}"), "").await;
    assert_eq!((gone.status, kept.exists()), (204, false));
}

#[tokio::test]
async fn a_cut_or_missing_file_is_not_listed_as_a_copy_and_the_rest_is() {
    let server = Fixture::new();
    let oldest = server.publish().await;
    server.pass(1);
    let cut = server.publish().await;
    let missing = server.publish().await;
    fs::write(server.file(&cut), &PNG[1..]).unwrap();
    fs::remove_file(server.file(&missing)).unwrap();
    let page = server.library("owner", "?limit=2").await.json();
    assert_eq!(page["items"], json!([]));
    let next = format!("?before={}", page["next"].as_str().unwrap());
    let rest = server.library("owner", &next).await.json();
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert_eq!(rest["items"][0]["publicId"], oldest);
    let page = server.page(1, "/library").await;
    let page = String::from_utf8_lossy(&page.body);
    assert!(page.contains(&oldest) && !page.contains(&cut) && !page.contains(&missing));
}

#[tokio::test]
async fn every_error_of_the_api_has_a_code() {
    let server = Fixture::new();
    let owner = [("authorization", "Bearer owner")];
    let id = server.publish().await;
    let open = server.create("image/png", PNG.len()).await;
    let (own, open) = (format!("{MEDIA}/{id}"), format!("{MEDIA}/{open}"));
    for (method, path, status, code) in [
        ("GET", "/api/nothing", 404, "not_found"),
        ("GET", "/api/user/1.0/library", 404, "not_found"),
        ("GET", "/api/1/media/unknown0", 404, "not_found"),
        (
            "DELETE",
            "/api/2/media/unknown0",
            400,
            "unsupported_version",
        ),
        ("GET", "/api/0/media", 400, "unsupported_version"),
        ("PATCH", MEDIA, 405, "wrong_method"),
        ("GET", "/api/1/media?before=x", 400, "invalid_request"),
        ("GET", "/api/1/media?limit=x", 400, "invalid_request"),
        ("POST", MEDIA, 400, "invalid_request"),
        ("PUT", &format!("{own}/content"), 400, "invalid_request"),
        (
            "PUT",
            &format!("{own}/content?offset=0"),
            409,
            "already_published",
        ),
        (
            "PUT",
            &format!("{open}/content?offset=1"),
            409,
            "wrong_offset",
        ),
    ] {
        let answer = server.ask(method, path, &owner).await;
        let body: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(
            (answer.status, &body["errorCode"]),
            (status, &json!(code)),
            "{method} {path}"
        );
        assert_eq!(body["status"], status);
    }
    let answer = server.ask("GET", MEDIA, &[]).await;
    let body: Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(
        (answer.status, &body["errorCode"]),
        (401, &json!("unauthorized"))
    );
    for (id, bytes, code) in [
        (&id, &b"another"[..], "hash_mismatch"),
        (&open[MEDIA.len() + 1..].to_owned(), PNG, "incomplete"),
    ] {
        let answer = server.complete(id, bytes).await;
        let body: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!((answer.status, &body["errorCode"]), (412, &json!(code)));
    }
}

#[tokio::test]
async fn a_time_over_the_maximum_becomes_the_maximum() {
    let server = Fixture::with(&[("PAPERSHOT_MAX_EXPIRY_DAYS", "7")]);
    let body = json!({"fileName": "x.png", "contentType": "image/png", "sizeBytes": PNG.len(), "expiresInDays": 30});
    let id = server.call(Method::POST, "", body.to_string()).await.json()["publicId"].clone();
    let id = id.as_str().unwrap();
    server.put(id, 0, PNG).await;
    assert_eq!(
        server.complete(id, PNG).await.json()["expiresAt"],
        START + 7 * DAY
    );
}

impl Fixture {
    /// By account 2.
    async fn limit(&self, path: &str, form: &str) -> u16 {
        self.page(2, "/library").await;
        let request = Request::post(path)
            .header("cookie", "__Host-papershot-session=session2")
            .header("origin", "https://shots.example.test")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form.to_owned().into());
        self.send(request.unwrap()).await.status
    }

    async fn begin(&self, name: &str, size: u64) -> Answer {
        let body = json!({"fileName": name, "contentType": "video/mp4", "sizeBytes": size});
        self.call(Method::POST, "", body.to_string()).await
    }

    async fn space(&self) -> (Value, Value) {
        let space = self.library("owner", "").await.json()["space"].clone();
        (space["usedBytes"].clone(), space["limitBytes"].clone())
    }
}

const GB: u64 = 1_000_000_000;

/// Of bytes: the free space of this computer has to hold what an upload announces.
const SMALL: &str = "UPDATE account SET space_limit_bytes = 1000";

#[tokio::test]
async fn two_uploads_at_once_cannot_pass_the_limit() {
    let server = Fixture::new();
    server.sql(SMALL);
    let (first, second) = tokio::join!(server.begin("a.mp4", 600), server.begin("b.mp4", 600));
    let mut answers = [first, second];
    answers.sort_by_key(|answer| answer.status);
    assert_eq!(answers.each_ref().map(|answer| answer.status), [200, 507]);
    let refusal: Value = serde_json::from_slice(&answers[1].body).unwrap();
    assert_eq!(refusal["errorCode"], "space_limit");
    assert_eq!(
        refusal["space"],
        json!({"usedBytes": 600, "limitBytes": 1000})
    );
    assert_eq!(server.space().await, (json!(600), json!(1000)));

    let id = answers[0].json()["publicId"].as_str().unwrap().to_owned();
    server.call(Method::DELETE, &format!("/{id}"), "").await;
    assert_eq!(server.begin("b.mp4", 1000).await.status, 200);
}

#[tokio::test]
async fn an_upload_holds_its_place_against_another_computer_until_an_hour_without_a_byte() {
    let server = Fixture::new();
    server.sql(SMALL);
    let size = 600;
    let first = server.begin("a.mp4", size).await.json();
    let first = first["publicId"].as_str().unwrap();
    server.pass(DAY / 24 - 1);
    assert_eq!(server.put(first, 0, &PNG[..9]).await.status, 200);
    server.pass(DAY / 24 - 1);
    jobs::sweep(&server.app).unwrap();
    assert_eq!(server.begin("a.mp4", size).await.status, 507);
    assert_eq!(server.put(first, 9, &PNG[9..]).await.status, 200);
    server.pass(DAY / 24);
    jobs::sweep(&server.app).unwrap();
    assert_eq!(server.begin("a.mp4", size).await.status, 200);
}

#[tokio::test]
async fn a_lowered_limit_deletes_nothing_and_the_own_one_goes_before_the_common_one() {
    let mut server = Fixture::with(&[("PAPERSHOT_ADMINS", "b@example.test")]);
    let id = server.publish().await;
    server.sql("UPDATE media SET size_bytes = 500000000");
    let own = "/admin/people/1/space";
    let restart = |server: &mut Fixture, common: &str| {
        let mut settings = settings(&server.dir);
        settings.insert("PAPERSHOT_ADMINS".into(), "b@example.test".into());
        settings.insert("PAPERSHOT_SPACE_LIMIT_GB".into(), common.into());
        server.app = open(settings, &server.clock);
    };
    assert_eq!(server.space().await.1, json!(GB));

    restart(&mut server, "0.2");
    assert_eq!(server.rows(&id), 1);
    assert_eq!(server.space().await, (json!(GB / 2), json!(GB / 5)));
    assert_eq!(server.begin("a.mp4", 1).await.status, 507);

    assert_eq!(server.limit(own, "gb=0.6&limit=own").await, 303);
    server.sql("UPDATE media SET size_bytes = 599999999");
    assert_eq!(server.begin("a.mp4", 1).await.status, 200);
    assert_eq!(server.begin("b.mp4", 1).await.status, 507);
    assert_eq!(server.limit(own, "gb=&limit=none").await, 303);
    assert_eq!(server.space().await.1, Value::Null);
    assert_eq!(server.begin("b.mp4", 1).await.status, 200);
    assert_eq!(server.limit(own, "gb=7&limit=own").await, 303);
    restart(&mut server, "0");
    assert_eq!(server.space().await.1, json!(7 * GB));
    assert_eq!(server.limit(own, "gb=&limit=common").await, 303);
    assert_eq!(server.space().await.1, Value::Null);
    restart(&mut server, "0.2");
    assert_eq!(server.space().await.1, json!(GB / 5));

    for bad in ["", "0", "-1", "NaN", "inf", "x"] {
        let form = format!("gb={bad}&limit=own");
        assert_eq!(server.limit(own, &form).await, 400, "{bad}");
    }
    assert_eq!(
        server
            .limit("/admin/people/9/space", "gb=1&limit=own")
            .await,
        404
    );
    assert_eq!(server.space().await.1, json!(GB / 5));
}

#[tokio::test]
async fn a_database_of_before_keeps_files_and_limits_of_persons_and_takes_the_common_one_from_the_settings()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("data/papershot.db")).unwrap();
    db.execute_batch(include_str!("../migrations/1.sql"))
        .unwrap();
    db.execute_batch(
        "UPDATE setting SET space_limit_bytes = 9000;
         INSERT INTO account (id, space_limit_bytes, created_at) VALUES (1, 5000, 0), (2, 0, 0), (3, NULL, 0);
         INSERT INTO media (public_id, account_id, file_name, content_type, size_bytes, created_at, received_at, expires_at)
         VALUES ('one', 1, 'a', 'image/png', 1, 7, 8, 9), ('two', 1, 'b', 'image/png', 1, 5, 8, 9);
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(db);
    let app = open(settings(&dir), &Arc::new(AtomicI64::new(START)));
    let limits = [1, 2, 3].map(|account| {
        let common = app.config.space_limit;
        crate::space::Space::of(&app.conn(), account, common, START)
            .unwrap()
            .limit
    });
    assert_eq!(limits, [Some(5000), None, Some(GB)]);
    let captured = "SELECT group_concat(captured_at ORDER BY id) FROM media";
    let captured: String = (app.conn())
        .query_row(captured, [], |row| row.get(0))
        .unwrap();
    assert_eq!(captured, "7,5");
}
