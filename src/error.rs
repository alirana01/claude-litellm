use std::fmt;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

/// Errors surfaced to the user. Messages must never contain credentials.
#[derive(Debug)]
pub enum Error {
    /// No configuration file exists yet.
    NotConfigured(PathBuf),
    /// No API key is stored in the credential store.
    MissingCredential,
    /// Any other failure, already phrased for the user.
    Msg(String),
}

impl Error {
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Msg(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotConfigured(path) => write!(
                f,
                "no configuration found at {}. Run `claude-litellm setup` first.",
                path.display()
            ),
            Error::MissingCredential => write!(
                f,
                "no LiteLLM API key found in the {} (service \"{}\"). \
                 Run `claude-litellm setup` or `claude-litellm rotate-key`.",
                crate::credentials::backend_name(),
                crate::credentials::SERVICE
            ),
            Error::Msg(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}
