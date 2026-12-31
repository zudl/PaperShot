use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::path::PathBuf;

use axum::http::{HeaderMap, header};
use openidconnect::url::Url;

use crate::admin::size;
use crate::auth;
use crate::space::{self, Limit};

const GB: u64 = 1_000_000_000;

pub struct Config {
    /// Origins without a trailing slash, the main one first.
    pub addresses: Vec<String>,
    /// Of all links, instead of the address they are asked at.
    link_url: Option<String>,
    pub name: String,
    pub port: u16,
    pub data: PathBuf,
    /// The folder of the application.
    pub client: Option<PathBuf>,
    pub max_file_bytes: u64,
    pub default_expiry_days: i64,
    pub max_expiry_days: i64,
    pub reserve_bytes: u64,
    /// Of the files of each person without a limit of their own.
    pub space_limit: Limit,
    pub auth: auth::Config,
}

impl Config {
    /// All problems at once, so that one start is enough to fix a new `.env`.
    pub fn read(source: HashMap<String, String>) -> Result<Self, Vec<String>> {
        let mut env = Env {
            source,
            problems: Vec::new(),
        };
        let max_expiry_days = env.number("PAPERSHOT_MAX_EXPIRY_DAYS", 30, 1..=3650) as i64;
        let addresses = addresses(&mut env);
        let config = Self {
            link_url: link_url(&mut env, &addresses),
            addresses,
            name: env.var("PAPERSHOT_NAME").unwrap_or("PaperShot".into()),
            port: env.number("PORT", 9023, 1..=65535) as u16,
            data: PathBuf::from(env.required("PAPERSHOT_DATA")),
            client: env.var("PAPERSHOT_CLIENT").map(PathBuf::from),
            max_file_bytes: env.number("PAPERSHOT_MAX_FILE_MB", 2048, 1..=1_000_000) << 20,
            default_expiry_days: env.number(
                "PAPERSHOT_DEFAULT_EXPIRY_DAYS",
                30.min(max_expiry_days as u64),
                1..=max_expiry_days as u64,
            ) as i64,
            max_expiry_days,
            reserve_bytes: env.number("PAPERSHOT_RESERVE_GB", 1, 0..=1_000_000) * GB,
            space_limit: space_limit(&mut env),
            auth: auth::Config::read(&mut env),
        };
        if env.problems.is_empty() {
            Ok(config)
        } else {
            Err(env.problems)
        }
    }

    pub fn base_url(&self) -> &str {
        &self.addresses[0]
    }

    /// The address a request came to; the main one when the proxy does not pass `Host` on.
    pub fn address(&self, headers: &HeaderMap) -> &str {
        let host = headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok());
        let host = host.unwrap_or_default().trim_end_matches(":443");
        let known = self.addresses.iter().find(|address| {
            let own = address.split_once("://").map(|(_, own)| own);
            own.is_some_and(|own| own.eq_ignore_ascii_case(host))
        });
        known.map_or(self.base_url(), String::as_str)
    }

    /// The id in a link of this server, given whole and at one of its addresses.
    pub fn id_in(&self, link: &str) -> Option<String> {
        let url = Url::parse(link).ok()?;
        let own = self.addresses.contains(&url.origin().ascii_serialization());
        let whole = matches!(url.query(), None | Some("download")) && url.fragment().is_none();
        let mut kinds = ["/m/", "/f/"].iter();
        let id = kinds.find_map(|kind| url.path().strip_prefix(kind))?;
        (own && whole).then(|| id.to_owned())
    }

    /// For the administrators, with the names in `.env`: nothing secret.
    pub fn settings(&self) -> Vec<(&'static str, &'static str, String)> {
        let days = |days| match days {
            1 => "1 day".into(),
            _ => format!("{days} days"),
        };
        let links = self.link_url.clone();
        let mut settings = self.auth.settings().to_vec();
        settings.extend([
            (
                "Default link expiry",
                "PAPERSHOT_DEFAULT_EXPIRY_DAYS, PAPERSHOT_MAX_EXPIRY_DAYS",
                format!(
                    "{}, max {}",
                    days(self.default_expiry_days),
                    days(self.max_expiry_days)
                ),
            ),
            (
                "Max file size",
                "PAPERSHOT_MAX_FILE_MB",
                size(self.max_file_bytes),
            ),
            (
                "Storage per person",
                "PAPERSHOT_SPACE_LIMIT_GB",
                self.space_limit.map_or("No limit".into(), space::short),
            ),
            (
                "Disk reserve",
                "PAPERSHOT_RESERVE_GB",
                size(self.reserve_bytes),
            ),
            ("Address", "PAPERSHOT_BASE_URL", self.base_url().into()),
            (
                "Backup addresses",
                "PAPERSHOT_RESERVE_URLS",
                self.addresses[1..].join(", "),
            ),
            (
                "Link URL",
                "PAPERSHOT_LINK_URL",
                links.unwrap_or_else(|| "Same as request address".into()),
            ),
        ]);
        settings
    }

    /// Under the address it is asked at a link also opens for others behind the same block.
    pub fn link_base(&self, headers: &HeaderMap) -> &str {
        let chosen = self.link_url.as_deref();
        chosen.unwrap_or_else(|| self.address(headers))
    }
}

pub struct Env {
    source: HashMap<String, String>,
    problems: Vec<String>,
}

impl Env {
    /// Empty counts as not set: compose passes `NAME=` that way.
    pub fn var(&self, name: &str) -> Option<String> {
        let value = self.source.get(name)?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    }

    /// Lower case; separated by commas or spaces.
    pub fn list(&self, name: &str) -> Vec<String> {
        self.var(name)
            .unwrap_or_default()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|item| !item.is_empty())
            .map(str::to_lowercase)
            .collect()
    }

    pub fn required(&mut self, name: &str) -> String {
        self.var(name).unwrap_or_else(|| {
            self.problem(format!("{name} is not set"));
            String::new()
        })
    }

    pub fn problem(&mut self, problem: String) {
        self.problems.push(problem);
    }

    /// The first value is the default.
    pub fn choice<const N: usize>(
        &mut self,
        name: &str,
        values: [&'static str; N],
    ) -> &'static str {
        let Some(value) = self.var(name) else {
            return values[0];
        };
        values
            .into_iter()
            .find(|known| *known == value)
            .unwrap_or_else(|| {
                self.problem(format!("{name} must be one of: {}", values.join(", ")));
                values[0]
            })
    }

    fn number(&mut self, name: &str, default: u64, range: RangeInclusive<u64>) -> u64 {
        let Some(value) = self.var(name) else {
            return default;
        };
        match value.parse() {
            Ok(number) if range.contains(&number) => number,
            _ => {
                self.problem(format!(
                    "{name} must be a whole number from {} to {}",
                    range.start(),
                    range.end()
                ));
                default
            }
        }
    }
}

fn space_limit(env: &mut Env) -> Limit {
    const NAME: &str = "PAPERSHOT_SPACE_LIMIT_GB";
    match env.var(NAME).as_deref() {
        None => Some(GB),
        Some("0") => None,
        Some(value) => {
            let limit = space::from_gigabytes(value);
            if limit.is_none() {
                env.problem(format!(
                    "{NAME} must be a number of GB from 0.01 to 1000000, or 0 for no limit"
                ));
            }
            limit
        }
    }
}

/// As browsers write it in Origin: lower case, without the default port.
fn origin(value: &str, local: bool) -> Option<String> {
    let url = Url::parse(value).ok()?;
    let local = local && matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    let fits = (url.scheme() == "https" || url.scheme() == "http" && local)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    fits.then(|| url.origin().ascii_serialization())
}

fn addresses(env: &mut Env) -> Vec<String> {
    let value = env.required("PAPERSHOT_BASE_URL");
    let main = origin(&value, true);
    if !value.is_empty() && main.is_none() {
        env.problem(
            "PAPERSHOT_BASE_URL must be https://<host> without a path (http only for localhost)"
                .into(),
        );
    }
    let mut addresses = vec![main.unwrap_or(value)];
    for value in env.list("PAPERSHOT_RESERVE_URLS") {
        match origin(&value, false) {
            Some(address) if !addresses.contains(&address) => addresses.push(address),
            Some(_) => {}
            None => env.problem(
                "PAPERSHOT_RESERVE_URLS must be https://<host>,https://<host> without paths".into(),
            ),
        }
    }
    addresses
}

fn link_url(env: &mut Env, addresses: &[String]) -> Option<String> {
    let value = env.var("PAPERSHOT_LINK_URL")?;
    let address = origin(&value, true).filter(|address| addresses.contains(address));
    if address.is_none() {
        env.problem(
            "PAPERSHOT_LINK_URL must be PAPERSHOT_BASE_URL or one of PAPERSHOT_RESERVE_URLS".into(),
        );
    }
    address
}
