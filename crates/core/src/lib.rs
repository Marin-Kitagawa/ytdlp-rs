//! ytdlp-core: the engine behind the CLI, the GPUI Kit desktop app and the
//! Android JNI surface.
//!
//! A port of yt-dlp is large; this crate keeps one seam — the `Extractor`
//! trait — so site coverage grows one module at a time without touching the
//! model, selector, or downloader.

pub mod auth;
pub mod download;
pub mod extractor;
pub mod http;
pub mod manifest;
pub mod model;
pub mod playlist;
pub mod postprocess;
pub mod queue;
pub mod repair;
pub mod selector;

pub use extractor::{extract, Ctx, Extractor};
pub use model::{human_bytes, Format, Info};
pub use selector::{
    ensure_audio, resolve, resolve_sorted, row_selector, SelectError, Selection, Selector,
    DEFAULT_SELECTOR,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Http(#[from] ureq::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Select(#[from] SelectError),
    #[error("unsupported URL: {0}")]
    Unsupported(String),
    #[error("no playable media found at {0}")]
    NoMedia(String),
    #[error("extractor error: {0}")]
    Extractor(String),
    #[error("download canceled")]
    Canceled,
    #[error("merge failed: {0}")]
    Merge(String),
    #[error("manifest error: {0}")]
    Manifest(String),
}

/// Convenience: extract and resolve with the default selector in one call.
pub fn probe(url: &str) -> Result<(Info, Selection), Error> {
    let info = extract(url)?;
    let selection = resolve(&info, DEFAULT_SELECTOR)?;
    Ok((info, selection))
}
