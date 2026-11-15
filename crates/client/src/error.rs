use std::fmt;

/// What can go wrong in the client.
#[derive(Debug)]
pub enum Error {
    /// The url is not `http://…`, `https://…` or `unix:///path`.
    InvalidUrl(String),
    /// The token cannot travel in an HTTP header.
    InvalidToken,
    /// `https://` needs the `tls` feature.
    TlsDisabled,
    /// The connection could not be made.
    Transport(tonic::transport::Error),
    /// The server answered with a gRPC error.
    Status(tonic::Status),
    /// The runner has no open stream right now.
    Disconnected,
    /// A checkpoint is limited to 64 KB.
    TooLarge(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(u) => {
                write!(f, "invalid Flow url {u:?} (use http://host:port, https://host or unix:///path)")
            }
            Self::InvalidToken => f.write_str("the token cannot be sent as an HTTP header"),
            Self::TlsDisabled => f.write_str("https needs the `tls` feature of radiance-flow-client"),
            Self::Transport(e) => write!(f, "transport: {e}"),
            Self::Status(s) => write!(f, "{}: {}", s.code(), s.message()),
            Self::Disconnected => f.write_str("the runner stream is not connected"),
            Self::TooLarge(n) => write!(f, "{n} bytes is over the 64 KB checkpoint limit"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(e) => Some(e),
            Self::Status(s) => Some(s),
            _ => None,
        }
    }
}

impl From<tonic::transport::Error> for Error {
    fn from(e: tonic::transport::Error) -> Self {
        Self::Transport(e)
    }
}

impl From<tonic::Status> for Error {
    fn from(s: tonic::Status) -> Self {
        Self::Status(s)
    }
}
