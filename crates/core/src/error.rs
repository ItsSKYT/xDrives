use thiserror::Error as E;

#[derive(Debug, Clone, E)]
pub enum Error {
    #[error("nie znaleziono: {0}")]
    NotFound(String),
    #[error("ścieżka nie istnieje: {0}")]
    PathNotFound(String),
    #[error("już istnieje: {0}")]
    Exists(String),
    #[error("odmowa dostępu: {0}")]
    Denied(String),
    #[error("katalog nie jest pusty")]
    NotEmpty,
    #[error("to nie jest katalog")]
    NotDir,
    #[error("to jest katalog")]
    IsDir,
    #[error("brak miejsca")]
    NoSpace,
    #[error("nieobsługiwane")]
    Unsupported,
    #[error("logowanie nieudane: {0}")]
    Auth(String),
    /// Serwer przedstawił inny klucz niż zapamiętany.
    #[error("{0}")]
    HostKey(String),
    /// Błąd przejściowy: operację można ponowić.
    #[error("połączenie: {0}")]
    Net(String),
    #[error("{0}")]
    Other(String),
}
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn transient(&self) -> bool {
        matches!(self, Error::Net(_))
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        match e.kind() {
            K::NotFound => Error::NotFound(e.to_string()),
            K::PermissionDenied => Error::Denied(e.to_string()),
            K::AlreadyExists => Error::Exists(e.to_string()),
            K::StorageFull => Error::NoSpace,
            K::DirectoryNotEmpty => Error::NotEmpty,
            K::ConnectionRefused => Error::Net("serwer odmówił połączenia".into()),
            K::TimedOut => Error::Net("serwer nie odpowiada".into()),
            K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe
            | K::UnexpectedEof | K::NotConnected => Error::Net(e.to_string()),
            _ => Error::Other(e.to_string()),
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Other(e.to_string())
    }
}
