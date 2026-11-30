#![doc = include_str!("../README.md")]

pub mod audio;
pub mod cache;
pub mod cost;
pub mod markdown;
pub mod request;
pub mod service;
pub mod stream;
pub mod terms;
pub mod timeline;
pub mod transcript;
pub mod transcript_json;
mod trim;
pub mod vad;

pub use request::RequestOptions;
pub use transcript::Response;
pub use trim::DEFAULT_PADDING;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{operation}: {source}")]
    Io {
        operation: String,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding transcription data: {0}")]
    Json(#[from] serde_json::Error),
    #[error("executing request to Deepgram: {}", causes(.0))]
    Http(#[source] reqwest::Error),
    #[error("decoding response JSON: {0}")]
    Response(#[source] serde_json::Error),
    #[error("deepgram API returned HTTP {status}: {body}")]
    Api { status: u16, body: String },
    #[error("operation cancelled")]
    Cancelled,
    #[error("{operation}: {source}")]
    Audio {
        operation: String,
        #[source]
        source: cli_deps::Error,
    },
    #[error("executing request to Deepgram: the request exceeded its deadline")]
    Deadline,
    /// Something looked up does not exist.
    #[error("{0}")]
    Missing(String),
}

impl From<reqwest::Error> for Error {
    /// Request addresses carry the vocabulary, so errors leave them out.
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// An error followed by what caused it, which reqwest leaves out of its message.
fn causes(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

pub(crate) fn io(operation: impl Into<String>, source: std::io::Error) -> Error {
    Error::Io {
        operation: operation.into(),
        source,
    }
}
