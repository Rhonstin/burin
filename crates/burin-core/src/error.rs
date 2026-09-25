use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{context}: {source}")]
    IoContext {
        context: String,
        #[source]
        source: io::Error,
    },
    #[error("command `{command}` failed: {message}")]
    Command { command: String, message: String },
    #[error("could not parse {what}: {message}")]
    Parse { what: &'static str, message: String },
    #[error("unsupported image format: {0}")]
    UnsupportedFormat(String),
    #[error("{0}")]
    Validation(String),
    #[error("the operation was cancelled")]
    Cancelled,
    #[error("verification failed: the data read back from {device} does not match the image")]
    VerificationFailed { device: String },
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) trait IoResultExt<T> {
    fn context(self, context: impl FnOnce() -> String) -> Result<T>;
}

impl<T> IoResultExt<T> for io::Result<T> {
    fn context(self, context: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|source| Error::IoContext {
            context: context(),
            source,
        })
    }
}
