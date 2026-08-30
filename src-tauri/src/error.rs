use serde::Serialize;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Message(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("already exists: {0}")]
    AlreadyExists(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("not a directory: {0}")]
    NotADirectory(String),

    #[error("is a directory: {0}")]
    IsADirectory(String),

    #[error("directory not empty: {0}")]
    DirectoryNotEmpty(String),

    #[error("invalid argument: {0}")]
    Invalid(String),

    #[error("not connected")]
    NotConnected,

    #[error("connection failed: {0}")]
    Connection(String),

    #[error("authentication failed: {0}")]
    Auth(String),

    #[error("timeout")]
    Timeout,

    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("keyring error: {0}")]
    Keyring(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("driver missing: {0}")]
    DriverMissing(String),

    #[error("mount failed: {0}")]
    Mount(String),

    #[error("oauth error: {0}")]
    Oauth(String),

    #[error("cancelled")]
    Cancelled,

    #[error("busy: {0}")]
    Busy(String),

    #[error("no space")]
    NoSpace,

    #[error("name too long: {0}")]
    NameTooLong(String),
}

impl AppError {
    pub fn msg(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }

    pub fn fuse_errno(&self) -> i32 {
        match self {
            Self::NotFound(_) => libc_enoent(),
            Self::AlreadyExists(_) => libc_eexist(),
            Self::PermissionDenied(_) | Self::Auth(_) => libc_eacces(),
            Self::NotADirectory(_) => libc_enotdir(),
            Self::IsADirectory(_) => libc_eisdir(),
            Self::DirectoryNotEmpty(_) => libc_enotempty(),
            Self::Invalid(_) => libc_einval(),
            Self::NotConnected | Self::Connection(_) => libc_eio(),
            Self::Timeout => libc_etimedout(),
            Self::Unsupported(_) => libc_enotsup(),
            Self::NoSpace => libc_enospc(),
            Self::NameTooLong(_) => libc_enametoolong(),
            Self::Busy(_) => libc_ebusy(),
            Self::Cancelled => libc_eintr(),
            _ => libc_eio(),
        }
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else if err.is_connect() {
            Self::Connection(err.to_string())
        } else if err.status().map(|s| s.as_u16()) == Some(401)
            || err.status().map(|s| s.as_u16()) == Some(403)
        {
            Self::Auth(err.to_string())
        } else if err.status().map(|s| s.as_u16()) == Some(404) {
            Self::NotFound(err.to_string())
        } else {
            Self::Http(err.to_string())
        }
    }
}

impl From<url::ParseError> for AppError {
    fn from(err: url::ParseError) -> Self {
        Self::Invalid(err.to_string())
    }
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

fn libc_enoent() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOENT
    }
    #[cfg(not(unix))]
    {
        2
    }
}
fn libc_eexist() -> i32 {
    #[cfg(unix)]
    {
        libc::EEXIST
    }
    #[cfg(not(unix))]
    {
        17
    }
}
fn libc_eacces() -> i32 {
    #[cfg(unix)]
    {
        libc::EACCES
    }
    #[cfg(not(unix))]
    {
        13
    }
}
fn libc_enotdir() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOTDIR
    }
    #[cfg(not(unix))]
    {
        20
    }
}
fn libc_eisdir() -> i32 {
    #[cfg(unix)]
    {
        libc::EISDIR
    }
    #[cfg(not(unix))]
    {
        21
    }
}
fn libc_enotempty() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOTEMPTY
    }
    #[cfg(not(unix))]
    {
        39
    }
}
fn libc_einval() -> i32 {
    #[cfg(unix)]
    {
        libc::EINVAL
    }
    #[cfg(not(unix))]
    {
        22
    }
}
fn libc_eio() -> i32 {
    #[cfg(unix)]
    {
        libc::EIO
    }
    #[cfg(not(unix))]
    {
        5
    }
}
fn libc_etimedout() -> i32 {
    #[cfg(unix)]
    {
        libc::ETIMEDOUT
    }
    #[cfg(not(unix))]
    {
        110
    }
}
fn libc_enotsup() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOTSUP
    }
    #[cfg(not(unix))]
    {
        95
    }
}
fn libc_enospc() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOSPC
    }
    #[cfg(not(unix))]
    {
        28
    }
}
fn libc_enametoolong() -> i32 {
    #[cfg(unix)]
    {
        libc::ENAMETOOLONG
    }
    #[cfg(not(unix))]
    {
        36
    }
}
fn libc_ebusy() -> i32 {
    #[cfg(unix)]
    {
        libc::EBUSY
    }
    #[cfg(not(unix))]
    {
        16
    }
}
fn libc_eintr() -> i32 {
    #[cfg(unix)]
    {
        libc::EINTR
    }
    #[cfg(not(unix))]
    {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_found_maps_to_enoent() {
        let err = AppError::NotFound("/missing".into());
        assert_eq!(err.fuse_errno(), libc_enoent());
        assert!(err.is_not_found());
    }
}
