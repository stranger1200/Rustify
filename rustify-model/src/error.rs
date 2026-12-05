use std::{error, fmt, io};

/// A failed Web API request.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum Error {
    WebApiError(String),
    WebApiStatus(u16),
}

impl error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::WebApiError(err) => f.write_str(err),
            Self::WebApiStatus(code) => write!(f, "Spotify responded with HTTP status {code}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::WebApiError(err.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::WebApiError(err.to_string())
    }
}
