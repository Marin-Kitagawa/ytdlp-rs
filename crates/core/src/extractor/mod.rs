pub mod direct;
pub mod generic;
pub mod youtube;

use once_cell::sync::Lazy;

use crate::http;
use crate::model::Info;
use crate::Error;

pub use direct::DirectExtractor;
pub use generic::GenericExtractor;
pub use youtube::YoutubeExtractor;

pub struct Ctx {
    pub agent: ureq::Agent,
    pub verbose: bool,
}

impl Ctx {
    pub fn new() -> Self {
        Self {
            agent: http::agent(),
            verbose: false,
        }
    }

    pub fn verbose() -> Self {
        Self {
            agent: http::agent(),
            verbose: true,
        }
    }

    pub fn log(&self, message: impl AsRef<str>) {
        if self.verbose {
            eprintln!("[ytdlp-rs] {}", message.as_ref());
        }
    }
}

impl Default for Ctx {
    fn default() -> Self {
        Self::new()
    }
}

/// One site (or one URL family) per implementation. Adding a site means adding
/// a module here and one line in `EXTRACTORS` — nothing else in the engine moves.
pub trait Extractor: Send + Sync {
    fn key(&self) -> &'static str;
    fn suitable(&self, url: &str) -> bool;
    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error>;
}

static EXTRACTORS: Lazy<Vec<Box<dyn Extractor>>> = Lazy::new(|| {
    vec![
        Box::new(YoutubeExtractor),
        Box::new(DirectExtractor),
        Box::new(GenericExtractor),
    ]
});

pub fn registry_keys() -> Vec<&'static str> {
    EXTRACTORS.iter().map(|e| e.key()).collect()
}

pub fn extract(url: &str) -> Result<Info, Error> {
    extract_with(&Ctx::new(), url)
}

pub fn extract_with(ctx: &Ctx, url: &str) -> Result<Info, Error> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(Error::Unsupported(format!(
            "`{url}` is not an http(s) URL; local files are not handled by the engine"
        )));
    }

    let mut last_error = None;
    for extractor in EXTRACTORS.iter() {
        if !extractor.suitable(url) {
            continue;
        }
        ctx.log(format!("trying extractor `{}` for {url}", extractor.key()));
        match extractor.extract(ctx, url) {
            Ok(info) => {
                ctx.log(format!(
                    "`{}` produced {} format(s)",
                    extractor.key(),
                    info.formats.len()
                ));
                return Ok(info);
            }
            Err(err) => {
                ctx.log(format!("`{}` failed: {err}", extractor.key()));
                last_error = Some(err);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| Error::Unsupported(url.to_string())))
}
