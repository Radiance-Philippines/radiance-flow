use std::fmt;

/// Engine errors; the server maps them to gRPC / Connect codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    NotFound(String),
    Invalid(String),
    /// The state does not allow it (a fenced lease, retrying a running job …).
    Precondition(String),
    Denied(String),
    AlreadyExists(String),
    /// Flow is stopping, the store is gone, or a limit was hit; try again later.
    Unavailable(String),
    Store(String),
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::Invalid(m) => write!(f, "invalid: {m}"),
            Error::Precondition(m) => write!(f, "{m}"),
            Error::Denied(m) => write!(f, "denied: {m}"),
            Error::AlreadyExists(m) => write!(f, "already exists: {m}"),
            Error::Unavailable(m) => write!(f, "unavailable: {m}"),
            Error::Store(m) => write!(f, "store: {m}"),
            Error::Internal(m) => write!(f, "internal: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match e {
            rusqlite::Error::QueryReturnedNoRows => Error::NotFound("row".into()),
            e => Error::Store(e.to_string()),
        }
    }
}

impl From<prost::DecodeError> for Error {
    fn from(e: prost::DecodeError) -> Self {
        Error::Store(format!("decode: {e}"))
    }
}
