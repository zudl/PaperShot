mod admin;
mod app;
mod auth;
#[cfg(test)]
mod auth_tests;
mod changes;
mod client;
mod config;
mod devices;
mod error;
mod jobs;
mod key;
mod library;
mod pages;
mod public;
mod space;
mod store;
mod telemetry;
#[cfg(test)]
mod tests;
mod thumbnail;
mod uploads;

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, MatchedPath, Path, Request};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{any, get};
use axum::{Router, extract::State};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use app::App;
use config::Config;
use error::{Code, Error, NOT_FOUND, Result};
use telemetry::Event;

const STOP_TIMEOUT: Duration = Duration::from_secs(8);

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        None => Config::read(std::env::vars().collect())
            .map_err(|problems| format!("Wrong settings:\n- {}", problems.join("\n- ")))
            .and_then(|config| run(config).map_err(|error| error.to_string())),
        Some("health") => ask_health(),
        Some(_) => Err("papershot-server         run the server\n\
             papershot-server health  exit 0 when the running server answers"
            .to_owned()),
    };
    if let Err(message) = result {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

pub fn router(app: &App) -> Router {
    let api = Router::new()
        .merge(uploads::router())
        .merge(library::router())
        .merge(devices::router())
        .route("/api/{*unknown}", any(no_call))
        .layer(middleware::map_response(error::uniform));
    Router::new()
        .merge(api)
        .merge(public::router(app))
        .merge(auth::router(app))
        .merge(client::router())
        .merge(pages::router(app))
        .merge(admin::router(app))
        .route("/health", get(health))
        .fallback(public::missing)
        .layer(DefaultBodyLimit::max(uploads::JSON_LIMIT))
        .layer(middleware::from_fn(finish))
        .with_state(app.clone())
}

async fn no_call(Path(path): Path<String>) -> Error {
    let version = path.split('/').next().unwrap_or_default();
    // That of the routes above.
    if version != "1" && version.parse::<u32>().is_ok() {
        return Error::Refused(Code::UnsupportedVersion, "No such version of the protocol");
    }
    NOT_FOUND
}

async fn finish(request: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = request.method().clone();
    // The route, never the path: ids are links to private files.
    let route = request.extensions().get::<MatchedPath>().cloned();
    let mut response = next.run(request).await;
    // Docker asks for the health twice a minute.
    if route.as_ref().map(MatchedPath::as_str) != Some("/health") {
        telemetry::count(Event::Request);
    }
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
    ] {
        response.headers_mut().insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    println!(
        "INFO {method} {} {} {} ms",
        route.as_ref().map_or("-", MatchedPath::as_str),
        response.status().as_u16(),
        start.elapsed().as_millis()
    );
    response
}

async fn health(State(app): State<App>) -> Result<&'static str> {
    app.db(|db| Ok(db.query_row("SELECT 1", [], |_| Ok("Ok"))?))
        .await
}

#[tokio::main]
async fn run(config: Config) -> Result<()> {
    telemetry::sample();
    let app = App::open(config, app::system_clock)?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, app.config.port))
        .await
        .map_err(|error| {
            Error::Internal(
                "The port is not free",
                format!("PORT {}: {error}", app.config.port),
            )
        })?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stopping = app.clone();
    let stop = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        stopping.changes.stop();
        tokio::spawn(async {
            tokio::time::sleep(STOP_TIMEOUT).await;
            println!("WARN stopped with open connections");
            std::process::exit(0);
        });
    };
    println!(
        "INFO {} runs on port {}",
        app.config.addresses.join(", "),
        app.config.port
    );
    jobs::start(&app);
    axum::serve(listener, router(&app))
        .with_graceful_shutdown(stop)
        .await?;
    println!("INFO stopped");
    Ok(())
}

fn ask_health() -> std::result::Result<(), String> {
    let ask = || -> std::io::Result<String> {
        let port = std::env::var("PORT")
            .ok()
            .and_then(|port| port.parse().ok());
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.unwrap_or(9023)))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer)
    };
    let answer = ask().map_err(|error| error.to_string())?;
    if answer.starts_with("HTTP/1.1 200") {
        return Ok(());
    }
    Err(answer
        .split("\r\n\r\n")
        .last()
        .unwrap_or_default()
        .to_owned())
}
