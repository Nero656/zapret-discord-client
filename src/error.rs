use std::{io, path::Path};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{action} ({path}): {source}")]
    Io {
        action: &'static str,
        path: String,
        source: io::Error,
    },
    #[error("ZIP: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTPS: {0}")]
    Network(#[from] reqwest::Error),
    #[error("{0}")]
    System(#[from] io::Error),
    #[error("Operation failed: {operation}. Rollback failed: {rollback}")]
    Rollback { operation: String, rollback: String },
    #[error("{stage}: {source}")]
    Step {
        stage: String,
        #[source]
        source: Box<Error>,
    },
}

impl Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn at_step(self, stage: impl Into<String>) -> Self {
        Self::Step {
            stage: stage.into(),
            source: Box::new(self),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub trait At<T> {
    fn at(self, action: &'static str, path: &Path) -> Result<T>;
}

impl<T> At<T> for io::Result<T> {
    fn at(self, action: &'static str, path: &Path) -> Result<T> {
        self.map_err(|source| Error::Io {
            action,
            path: path.display().to_string(),
            source,
        })
    }
}
