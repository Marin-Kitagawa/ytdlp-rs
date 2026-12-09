//! Shared HTTP client construction and a thin request helper that applies the
//! yt-dlp-style network options (user agent, referer, cookies, proxy).
//!
//! One agent per operation keeps connection reuse local without a global
//! mutable singleton (important for the Android FFI surface, which can run
//! several extractions concurrently). Cookies are held in the `Ctx` jar behind
//! a mutex so the helper can absorb `Set-Cookie` headers and replay them.

use std::sync::Mutex;
use std::time::Duration;

use crate::auth::{CookieJar, NetOptions};

pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
     Chrome/124.0 Safari/537.36 ytdlp-rs/0.1";

/// Build an agent with the historical defaults. Existing callers (such as the
/// downloader) keep this behaviour.
pub fn agent() -> ureq::Agent {
    agent_with(&NetOptions::default())
}

/// Build an agent that applies the proxy and user agent from `net`. Referer
/// and cookies are per-request concerns and are handled by [`Request`].
pub fn agent_with(net: &NetOptions) -> ureq::Agent {
    let user_agent = net
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
        .unwrap_or(USER_AGENT);

    let mut builder = ureq::AgentBuilder::new()
        .user_agent(user_agent)
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .redirects(8);

    if let Some(proxy) = net
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match ureq::Proxy::new(proxy) {
            Ok(proxy) => builder = builder.proxy(proxy),
            // A bad proxy string must not make every extraction panic; fall
            // back to a direct connection and let the caller see the failure.
            Err(err) => eprintln!("[ytdlp-rs] ignoring invalid proxy `{proxy}`: {err}"),
        }
    }

    builder.build()
}

/// A per-request builder that applies cookies, referer and user agent without
/// repeating the bookkeeping in every extractor.
pub struct Request<'a> {
    agent: &'a ureq::Agent,
    net: &'a NetOptions,
    cookies: &'a Mutex<CookieJar>,
    url: String,
    referer: Option<String>,
    user_agent: Option<String>,
}

impl<'a> Request<'a> {
    pub fn new(
        agent: &'a ureq::Agent,
        net: &'a NetOptions,
        cookies: &'a Mutex<CookieJar>,
        url: &str,
    ) -> Self {
        Self {
            agent,
            net,
            cookies,
            url: url.to_string(),
            referer: None,
            user_agent: None,
        }
    }

    /// Override the referer for this request only.
    pub fn referer(mut self, referer: impl Into<String>) -> Self {
        self.referer = Some(referer.into());
        self
    }

    /// Override the user agent for this request only.
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    pub fn get(self) -> Result<ureq::Response, ureq::Error> {
        let request = self.agent.get(&self.url);
        self.send(request)
    }

    pub fn head(self) -> Result<ureq::Response, ureq::Error> {
        let request = self.agent.head(&self.url);
        self.send(request)
    }

    pub fn post(self, body: &[u8], content_type: &str) -> Result<ureq::Response, ureq::Error> {
        let request = self.agent.post(&self.url).set("Content-Type", content_type);
        self.send_bytes(request, body)
    }

    fn send(self, request: ureq::Request) -> Result<ureq::Response, ureq::Error> {
        let response = self.apply(request).call()?;
        self.capture(&response);
        Ok(response)
    }

    fn send_bytes(
        self,
        request: ureq::Request,
        body: &[u8],
    ) -> Result<ureq::Response, ureq::Error> {
        let response = self.apply(request).send_bytes(body)?;
        self.capture(&response);
        Ok(response)
    }

    fn apply(&self, mut request: ureq::Request) -> ureq::Request {
        if let Some(cookie) = self.cookie_header() {
            request = request.set("Cookie", &cookie);
        }
        if let Some(referer) = self
            .referer
            .as_deref()
            .or(self.net.referer.as_deref())
            .map(str::trim)
            .filter(|referer| !referer.is_empty())
        {
            request = request.set("Referer", referer);
        }
        if let Some(user_agent) = self
            .user_agent
            .as_deref()
            .or(self.net.user_agent.as_deref())
            .map(str::trim)
            .filter(|agent| !agent.is_empty())
        {
            request = request.set("User-Agent", user_agent);
        }
        request
    }

    fn cookie_header(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Ok(jar) = self.cookies.lock() {
            if let Some(header) = jar.header_for(&self.url) {
                parts.push(header);
            }
        }
        for raw in &self.net.cookies {
            let raw = raw.trim();
            if !raw.is_empty() {
                parts.push(raw.to_string());
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }

    fn capture(&self, response: &ureq::Response) {
        let set_cookies: Vec<String> = response
            .all("set-cookie")
            .into_iter()
            .map(str::to_string)
            .collect();
        if set_cookies.is_empty() {
            return;
        }
        if let Ok(mut jar) = self.cookies.lock() {
            for header in set_cookies {
                jar.store_set_cookie(&self.url, &header);
            }
        }
    }
}

pub struct HeadMeta {
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
}

/// Best-effort HEAD. Many CDNs reject HEAD; callers must treat this as advisory.
pub fn head(agent: &ureq::Agent, url: &str) -> HeadMeta {
    match agent.head(url).call() {
        Ok(resp) => HeadMeta {
            content_type: resp.header("content-type").map(str::to_string),
            content_length: resp
                .header("content-length")
                .and_then(|v| v.trim().parse().ok()),
        },
        Err(_) => HeadMeta {
            content_type: None,
            content_length: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn default_agent_builds() {
        let _ = agent_with(&NetOptions::default());
    }

    #[test]
    fn agent_with_applies_proxy() {
        // A local listener stands in for the proxy: if the agent uses the
        // proxy, it connects here even though the destination host does not
        // resolve. No internet access is required.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local proxy");
        let addr = listener.local_addr().expect("local address");
        let (tx, rx) = mpsc::channel();

        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 64];
                let _ = stream.read(&mut buf);
                let _ = tx.send(());
            }
        });

        let net = NetOptions {
            proxy: Some(format!("http://{addr}")),
            ..Default::default()
        };
        let agent = agent_with(&net);
        let _ = agent
            .get("http://proxy-test.invalid/media.mp4")
            .timeout(Duration::from_secs(5))
            .call();

        rx.recv_timeout(Duration::from_secs(5))
            .expect("the agent should have contacted the proxy");
        let _ = handle.join();
    }

    #[test]
    fn request_merges_jar_and_raw_cookies() {
        let agent = agent();
        let net = NetOptions {
            cookies: vec!["manual=1".into(), " ".into()],
            ..Default::default()
        };
        let mut jar = CookieJar::new();
        jar.store_set_cookie("https://x.test/a", "sid=abc; Path=/");
        let jar = Mutex::new(jar);
        let request = Request::new(&agent, &net, &jar, "https://x.test/a");

        let header = request.cookie_header().expect("cookie header");
        assert!(header.contains("sid=abc"));
        assert!(header.contains("manual=1"));
    }

    #[test]
    fn request_has_no_cookie_header_when_empty() {
        let agent = agent();
        let net = NetOptions::default();
        let jar = Mutex::new(CookieJar::new());
        let request = Request::new(&agent, &net, &jar, "https://x.test/");
        assert!(request.cookie_header().is_none());
    }
}
