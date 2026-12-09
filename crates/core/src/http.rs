//! Shared HTTP client construction. One agent per operation keeps cookies and
//! connection reuse local without a global mutable singleton (important for the
//! Android FFI surface, which can run several extractions concurrently).

use std::time::Duration;

pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
     Chrome/124.0 Safari/537.36 ytdlp-rs/0.1";

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .redirects(8)
        .build()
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
