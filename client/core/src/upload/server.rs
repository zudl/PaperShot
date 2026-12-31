use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::Uri;

use super::{Failure, service};
use crate::brand;

/// The protocol of this client: `service::API`.
const API: u32 = 1;
/// Without a version: it says which ones the server has.
const PATH: &str = "/api/server";

pub const NEWER: &str = concat!(
    "This server requires a newer version of ",
    env!("APP_NAME"),
    ". Update ",
    env!("APP_NAME"),
    "."
);
pub const UNREACHABLE: &str = "Cannot reach the server.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub address: String,
    /// Which one it is; empty: of a preset, not asked yet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    pub name: String,
    /// 0: of a preset, not asked yet.
    pub max_file_bytes: u64,
    pub max_expiry_days: u16,
}

#[derive(Clone, Debug, Deserialize)]
struct Versions {
    min: u32,
    max: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    api: Versions,
    pub name: String,
    pub max_file_bytes: u64,
    pub max_expiry_days: u16,
    pub key: String,
    /// Only for a token.
    pub addresses: Option<Vec<String>>,
    #[serde(default)]
    pub proof: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Choice {
    #[default]
    BuiltIn,
    Own(Server),
    /// What the file has in its place. Kept there: a start without it would upload to the built-in
    /// server.
    Broken(Value),
}

impl Choice {
    pub fn from_value(value: &Value) -> Self {
        if value.is_null() {
            return Self::BuiltIn;
        }
        let server = Server::deserialize(value).ok().and_then(|server| {
            let address = address(&server.address);
            (server.max_expiry_days > 0).then_some(Server {
                address: address.ok()?,
                ..server
            })
        });
        server.map_or_else(|| Self::Broken(value.clone()), Self::Own)
    }

    pub fn unknown() -> Self {
        Self::Broken(json!("unknown"))
    }

    pub fn to_value(&self) -> Option<Value> {
        match self {
            Self::BuiltIn => None,
            Self::Own(server) => Some(json!(server)),
            Self::Broken(value) => Some(value.clone()),
        }
    }

    /// `None`: nothing can be uploaded.
    pub fn origin(&self) -> Option<String> {
        if let Some(address) = forced() {
            return Some(address);
        }
        match self {
            Self::BuiltIn => brand::SERVER.map(Into::into),
            Self::Own(server) => Some(server.address.clone()),
            Self::Broken(_) => None,
        }
    }
}

/// For development: wins over the settings.
pub fn forced() -> Option<String> {
    let address = std::env::var("PAPERSHOT_BASE_URL").ok()?;
    Some(address.trim_end_matches('/').to_owned())
}

pub fn is_default(address: &str) -> bool {
    brand::SERVER == Some(address)
}

pub fn host(address: &str) -> &str {
    address.split_once("://").map_or(address, |(_, host)| host)
}

pub fn address(typed: &str) -> Result<String, &'static str> {
    const NONE: &str = "Enter an address like https://shots.example.com.";
    let typed = typed.trim().trim_end_matches('/');
    let full = if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    };
    let uri: Uri = full.parse().map_err(|_| NONE)?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
        return Err(NONE);
    };
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return Err(NONE);
    }
    if uri.path() != "/" || uri.query().is_some() {
        return Err("Enter the address without a path.");
    }
    // The parser takes any digits, and the connection would go to the port of the scheme.
    let port = match authority.as_str()[authority.host().len()..].strip_prefix(':') {
        Some(port) => match (scheme, port.parse::<u16>()) {
            (_, Ok(0) | Err(_)) => return Err("Port must be a number from 1 to 65535."),
            ("https", Ok(443)) | ("http", Ok(80)) => String::new(),
            (_, Ok(port)) => format!(":{port}"),
        },
        None => String::new(),
    };
    let host = authority.host().to_lowercase();
    match scheme {
        "https" => {}
        "http" if matches!(host.as_str(), "localhost" | "127.0.0.1") => {}
        "http" => return Err("Use https:// (http:// is only allowed for localhost)."),
        _ => return Err(NONE),
    }
    Ok(format!("{scheme}://{host}{port}"))
}

/// `nonce`: what the proof is to be of.
pub fn ask(
    address: &str,
    nonce: &str,
    token: Option<&str>,
    wait: Duration,
) -> Result<Info, &'static str> {
    const OTHER: &str = concat!("No ", env!("APP_NAME"), " server found at this address.");
    let agent = service::agent(wait);
    let mut request = agent.get(format!("{address}{PATH}?address={address}&nonce={nonce}"));
    if let Some(token) = token {
        request = request
            .header("Authorization", format!("Bearer {token}"))
            .header(service::APP, service::app());
    }
    let response = request.call();
    let response = response.map_err(|_| UNREACHABLE)?;
    let info: Info = match response.status().as_u16() {
        200 => service::json(response).map_err(|failure| match failure {
            Failure::Network => UNREACHABLE,
            _ => OTHER,
        })?,
        500..=599 => return Err("The server returned an error. Try again later."),
        _ => return Err(OTHER),
    };
    if info.api.min > API {
        return Err(NEWER);
    }
    if info.api.max < API {
        return Err(concat!(
            "This server is too old for this version of ",
            env!("APP_NAME"),
            ". Ask its administrator to update it."
        ));
    }
    if info.max_file_bytes == 0 || info.max_expiry_days == 0 || info.key.is_empty() {
        return Err(OTHER);
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_never_goes_over_http_to_another_computer() {
        let ok = [
            ("shots.example.com/", "https://shots.example.com"),
            (
                "https://Shots.Example.com:8443/",
                "https://shots.example.com:8443",
            ),
            ("http://localhost:9023", "http://localhost:9023"),
            ("http://127.0.0.1", "http://127.0.0.1"),
        ];
        for (typed, expected) in ok {
            assert_eq!(address(typed).as_deref(), Ok(expected), "{typed}");
        }
        for typed in [
            "",
            "http://example.com",
            "http://8.8.8.8",
            "http://localhost.example.com",
            "http://192.168.1.4",
            "http://nas.local",
            "http://127.0.0.1.example.com",
            "http://localhost@example.com",
            "https://example.com:99999",
            "https://example.com:0",
            "https://example.com:",
            "https://user@example.com",
            "https://example.com/shots",
            "https://example.com?a",
            "ftp://example.com",
        ] {
            assert!(address(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn a_broken_server_in_the_settings_is_kept_and_never_the_built_in_one() {
        let saved = |address: &str| json!({"address": address, "name": "Own", "maxFileBytes": 9, "maxExpiryDays": 90});
        let origin = Choice::from_value(&saved("https://Own.test/")).origin();
        assert_eq!(origin.as_deref(), Some("https://own.test"));
        for broken in [
            saved("https://own.test:99999"),
            json!({}),
            json!("own.test"),
        ] {
            let choice = Choice::from_value(&broken);
            assert_eq!(choice.origin(), None);
            assert_eq!(choice.to_value(), Some(broken));
        }
    }
}
