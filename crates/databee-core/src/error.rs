use databee_adapter::AdapterError;

use crate::project::ProjectError;

/// Operating or runtime failure (as opposed to diagnostics about the model).
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    Config(String),
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error(transparent)]
    Adapter(#[from] AdapterError),
}
