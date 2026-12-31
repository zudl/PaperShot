use std::{fmt, io};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::ErrorCode;
use serde_json::json;

use crate::space::Space;
use crate::telemetry;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The apps act on it, never on the message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Code {
    InvalidRequest,
    Unauthorized,
    /// Of the protocol. Never `NotFound`: that says a file is gone.
    UnsupportedVersion,
    NotFound,
    WrongMethod,
    TimedOut,
    WrongOffset,
    AlreadyPublished,
    Incomplete,
    HashMismatch,
    WrongType,
    TooLarge,
    DiskFull,
    Internal,
}

impl Code {
    fn parts(self) -> (StatusCode, &'static str) {
        match self {
            Self::InvalidRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::UnsupportedVersion => (StatusCode::BAD_REQUEST, "unsupported_version"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::WrongMethod => (StatusCode::METHOD_NOT_ALLOWED, "wrong_method"),
            Self::TimedOut => (StatusCode::REQUEST_TIMEOUT, "timed_out"),
            Self::WrongOffset => (StatusCode::CONFLICT, "wrong_offset"),
            Self::AlreadyPublished => (StatusCode::CONFLICT, "already_published"),
            Self::Incomplete => (StatusCode::PRECONDITION_FAILED, "incomplete"),
            Self::HashMismatch => (StatusCode::PRECONDITION_FAILED, "hash_mismatch"),
            Self::WrongType => (StatusCode::PRECONDITION_FAILED, "wrong_type"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Self::DiskFull => (StatusCode::INSUFFICIENT_STORAGE, "disk_full"),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// Shown to the caller.
    Refused(Code, &'static str),
    /// The person has no room for the upload.
    Full(Space),
    /// Never shown to the caller: a fixed reason for the administrators, the details only for the log.
    Internal(&'static str, String),
}

pub const NOT_FOUND: Error = Error::Refused(Code::NotFound, "Not found");
pub const NO_SPACE: Error = Error::Refused(Code::DiskFull, "Not enough free space on the server");

pub fn refuse<T>(code: Code, message: &'static str) -> Result<T> {
    Err(Error::Refused(code, message))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Refused(_, message) => f.write_str(message),
            Self::Full(space) => write!(f, "Space limit: {}", space.text()),
            Self::Internal(_, details) => f.write_str(details),
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let ((status, code), message, space) = match self {
            Self::Refused(code, message) => (code.parts(), message, None),
            Self::Full(space) => (
                (StatusCode::INSUFFICIENT_STORAGE, "space_limit"),
                "Your space on the server is full",
                Some(space),
            ),
            Self::Internal(reason, details) => {
                telemetry::error(reason, details);
                (Code::Internal.parts(), "Internal error", None)
            }
        };
        let mut body =
            json!({"status": status.as_u16(), "errorCode": code, "errorMessage": message});
        if let Some(space) = space {
            body["space"] = json!(space);
        }
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

/// What axum refuses by itself, a query or a method, gets the form of all errors: another one means to the apps that
/// a stranger answers in the place of the server.
pub async fn uniform(response: Response) -> Response {
    let (status, headers) = (response.status(), response.headers());
    let json = headers.get(header::CONTENT_TYPE);
    if status.as_u16() < 400 || json.is_some_and(|kind| kind == "application/json") {
        return response;
    }
    let code = match status {
        StatusCode::METHOD_NOT_ALLOWED => Code::WrongMethod,
        StatusCode::PAYLOAD_TOO_LARGE => Code::TooLarge,
        _ if status.is_server_error() => Code::Internal,
        _ => Code::InvalidRequest,
    };
    let allow = headers.get(header::ALLOW).cloned();
    let mut response = Error::Refused(code, "Invalid request").into_response();
    if let Some(allow) = allow {
        response.headers_mut().insert(header::ALLOW, allow);
    }
    response
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull => NO_SPACE,
            _ => Self::Internal("Reading or writing files failed", format!("io: {error}")),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DiskFull) => NO_SPACE,
            _ => Self::Internal("The database failed", format!("database: {error}")),
        }
    }
}

impl From<JsonRejection> for Error {
    fn from(rejection: JsonRejection) -> Self {
        match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => {
                Self::Refused(Code::TooLarge, "Request body is too large")
            }
            _ => Self::Refused(Code::InvalidRequest, "Invalid request body"),
        }
    }
}
