pub mod direct;
pub mod generic;
pub mod sites;
pub mod sites10;
pub mod sites11;
pub mod sites12;
pub mod sites13;
pub mod sites14;
pub mod sites15;
pub mod sites16;
pub mod sites17;
pub mod sites18;
pub mod sites19;
pub mod sites2;
pub mod sites3;
pub mod sites4;
pub mod sites5;
pub mod sites6;
pub mod sites7;
pub mod sites8;
pub mod sites9;
pub mod youtube;

use std::sync::{Arc, Mutex};

use once_cell::sync::Lazy;

use crate::auth::{CookieJar, NetOptions};
use crate::http;
use crate::model::Info;
use crate::Error;

pub use direct::DirectExtractor;
pub use generic::GenericExtractor;
pub use sites::all as site_extractors;
pub use sites10::all as site_extractors10;
pub use sites11::all as site_extractors11;
pub use sites12::all as site_extractors12;
pub use sites13::all as site_extractors13;
pub use sites14::all as site_extractors14;
pub use sites15::all as site_extractors15;
pub use sites16::all as site_extractors16;
pub use sites17::all as site_extractors17;
pub use sites18::all as site_extractors18;
pub use sites19::all as site_extractors19;
pub use sites2::all as site_extractors2;
pub use sites3::all as site_extractors3;
pub use sites4::all as site_extractors4;
pub use sites5::all as site_extractors5;
pub use sites6::all as site_extractors6;
pub use sites7::all as site_extractors7;
pub use sites8::all as site_extractors8;
pub use sites9::all as site_extractors9;
pub use youtube::YoutubeExtractor;

pub struct Ctx {
    pub agent: ureq::Agent,
    pub verbose: bool,
    /// User agent, referer, proxy and cookie options for this operation.
    pub net: NetOptions,
    /// Cookies loaded from `net.cookie_file`, plus any captured `Set-Cookie`
    /// headers. Shared behind `Arc<Mutex<_>>` so `Request` can absorb responses.
    pub cookies: Arc<Mutex<CookieJar>>,
}

impl Ctx {
    pub fn new() -> Self {
        Self::with_net(NetOptions::default())
    }

    pub fn verbose() -> Self {
        Self {
            verbose: true,
            ..Self::new()
        }
    }

    /// Build a context with network/auth options. A missing or unreadable
    /// cookie file is logged and treated as an empty jar, so extraction can
    /// still proceed (matching the engine's best-effort style).
    pub fn with_net(net: NetOptions) -> Self {
        Self::build(net, false)
    }

    /// Like [`Ctx::with_net`] but with verbose extractor logging.
    pub fn verbose_with_net(net: NetOptions) -> Self {
        Self::build(net, true)
    }

    fn build(net: NetOptions, verbose: bool) -> Self {
        let agent = http::agent_with(&net);
        let jar = net
            .cookie_file
            .as_ref()
            .and_then(|path| match CookieJar::load(path) {
                Ok(jar) => Some(jar),
                Err(err) => {
                    eprintln!(
                        "[ytdlp-rs] could not read cookie file {}: {err}",
                        path.display()
                    );
                    None
                }
            })
            .unwrap_or_default();

        Self {
            agent,
            verbose,
            net,
            cookies: Arc::new(Mutex::new(jar)),
        }
    }

    /// Start a request that applies the context's user agent, referer and
    /// cookies, and captures `Set-Cookie` from the response.
    pub fn request(&self, url: &str) -> http::Request<'_> {
        http::Request::new(&self.agent, &self.net, &self.cookies, url)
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
    let mut list: Vec<Box<dyn Extractor>> = vec![Box::new(YoutubeExtractor)];
    // Dropbox shared links end in a media extension; match them before direct.
    list.extend(site_extractors9());
    // Commons page URLs end in .webm; match Wikimedia before direct.
    list.extend(site_extractors16());
    list.push(Box::new(DirectExtractor));
    // Site-specific extractors beat the generic HTML fallback.
    list.extend(site_extractors());
    list.extend(site_extractors2());
    list.extend(site_extractors3());
    list.extend(site_extractors4());
    list.extend(site_extractors5());
    list.extend(site_extractors6());
    list.extend(site_extractors7());
    list.extend(site_extractors8());
    list.extend(site_extractors10());
    list.extend(site_extractors11());
    list.extend(site_extractors12());
    list.extend(site_extractors13());
    list.extend(site_extractors14());
    list.extend(site_extractors15());
    list.extend(site_extractors17());
    list.extend(site_extractors18());
    list.extend(site_extractors19());
    list.push(Box::new(GenericExtractor));
    list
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
