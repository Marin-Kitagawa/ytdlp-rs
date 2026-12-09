//! yt-dlp-style network options and a small cookie engine.
//!
//! The cookie support mirrors the parts of yt-dlp's `--cookies` handling that
//! matter to the engine: reading Netscape `cookies.txt` files (including the
//! `#HttpOnly_` prefix), matching cookies against a request URL with
//! domain/path/secure/expiry rules, and absorbing `Set-Cookie` headers from
//! responses so later requests reuse them. Nothing is persisted; the jar lives
//! for the lifetime of a [`Ctx`](crate::Ctx).
//!
//! Browser cookie extraction (`--cookies-from-browser`) is deliberately not
//! implemented here.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use url::Url;

/// Network and authentication options shared by the CLI, desktop app and FFI
/// surface. All fields are optional; `NetOptions::default()` reproduces the
/// historical engine behaviour.
#[derive(Clone, Debug, Default)]
pub struct NetOptions {
    /// Override the built-in browser-like user agent.
    pub user_agent: Option<String>,
    /// Default `Referer` header for requests.
    pub referer: Option<String>,
    /// Proxy URL, e.g. `http://127.0.0.1:8080` or `socks5://host:1080`.
    pub proxy: Option<String>,
    /// Netscape-format `cookies.txt` to load at startup.
    pub cookie_file: Option<std::path::PathBuf>,
    /// Raw `name=value` pairs (the CLI's `--add-cookie`/`--cookies` equivalent).
    /// They are appended verbatim to the `Cookie` header of every request.
    pub cookies: Vec<String>,
}

/// A single cookie. `expires == None` is a session cookie (Netscape expiry 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    pub domain: String,
    /// Whether the cookie applies to subdomains (leading dot / TRUE column).
    pub include_subdomains: bool,
    pub path: String,
    pub secure: bool,
    /// Absolute Unix expiry; `None` means session-only.
    pub expires: Option<u64>,
    pub name: String,
    pub value: String,
    pub http_only: bool,
}

impl Cookie {
    fn is_expired(&self, now: u64) -> bool {
        matches!(self.expires, Some(expires) if expires <= now)
    }
}

/// A minimal in-memory cookie jar.
#[derive(Clone, Debug, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    /// Read a Netscape `cookies.txt` file. Malformed lines are skipped; only
    /// I/O failures are reported.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let contents = fs::read(path)?;
        Ok(Self::from_netscape(&String::from_utf8_lossy(&contents)))
    }

    /// Parse the contents of a Netscape `cookies.txt` file.
    pub fn from_netscape(contents: &str) -> Self {
        let now = now_secs();
        let cookies = contents
            .lines()
            .filter_map(parse_netscape_line)
            .filter(|cookie| !cookie.is_expired(now))
            .collect();
        Self { cookies }
    }

    /// Build a `Cookie` header value for `url`, or `None` when nothing matches.
    pub fn header_for(&self, url: &str) -> Option<String> {
        let url = Url::parse(url).ok()?;
        let host = url.host_str()?;
        let scheme = url.scheme();
        let path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };
        let now = now_secs();

        let mut matched: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|cookie| !cookie.is_expired(now))
            .filter(|cookie| domain_matches(host, cookie))
            .filter(|cookie| path_matches(path, &cookie.path))
            .filter(|cookie| !cookie.secure || scheme == "https")
            .collect();
        // Longer paths are more specific and should come first (RFC 6265 5.4).
        matched.sort_by(|a, b| b.path.len().cmp(&a.path.len()));

        if matched.is_empty() {
            return None;
        }
        Some(
            matched
                .iter()
                .map(|cookie| format!("{}={}", cookie.name, cookie.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Store a cookie, replacing any existing cookie with the same
    /// name/domain/path. An already-expired cookie deletes the old entry.
    pub fn store(&mut self, cookie: Cookie) {
        let expired = cookie.is_expired(now_secs());
        self.cookies.retain(|existing| {
            !(existing.name == cookie.name
                && existing.domain == cookie.domain
                && existing.path == cookie.path)
        });
        if !expired {
            self.cookies.push(cookie);
        }
    }

    /// Absorb one `Set-Cookie` header seen while fetching `url`.
    pub fn store_set_cookie(&mut self, url: &str, header: &str) {
        if let Some(cookie) = parse_set_cookie(url, header) {
            self.store(cookie);
        }
    }
}

/// Parse one Netscape `cookies.txt` line. The format is seven tab-separated
/// fields (whitespace is tolerated):
/// `domain, include_subdomains, path, secure, expiry, name, value`.
fn parse_netscape_line(line: &str) -> Option<Cookie> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return None;
    }

    let (line, http_only) = if let Some(rest) = line.strip_prefix("#HttpOnly_") {
        (rest, true)
    } else if line.starts_with('#') {
        return None;
    } else {
        (line, false)
    };

    let fields: Vec<&str> = if line.split('\t').count() == 7 {
        line.split('\t').collect()
    } else {
        let split: Vec<&str> = line.split_whitespace().collect();
        if split.len() != 7 {
            return None;
        }
        split
    };

    let domain_field = fields[0].trim();
    if domain_field.is_empty() {
        return None;
    }
    let had_dot = domain_field.starts_with('.');
    let domain = domain_field.trim_start_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return None;
    }
    let include_subdomains = had_dot || fields[1].trim().eq_ignore_ascii_case("TRUE");
    let path = match fields[2].trim() {
        "" => "/".to_string(),
        "/" => "/".to_string(),
        path => path.to_string(),
    };
    let secure = fields[3].trim().eq_ignore_ascii_case("TRUE");
    let expires = match fields[4].trim().parse::<u64>() {
        Ok(0) | Err(_) => None,
        Ok(epoch) => Some(epoch),
    };
    let name = fields[5].trim().to_string();
    if name.is_empty() {
        return None;
    }
    let value = fields[6].trim().to_string();

    Some(Cookie {
        domain,
        include_subdomains,
        path,
        secure,
        expires,
        name,
        value,
        http_only,
    })
}

fn domain_matches(host: &str, cookie: &Cookie) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let domain = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
    if host == domain {
        return true;
    }
    cookie.include_subdomains
        && host.len() > domain.len()
        && host.ends_with(&domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/')
}

/// Parse a `Set-Cookie` header relative to the URL that produced it.
pub fn parse_set_cookie(url: &str, header: &str) -> Option<Cookie> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let request_path = if url.path().is_empty() {
        "/"
    } else {
        url.path()
    };

    let mut segments = header.split(';');
    let (name, value) = segments.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut cookie = Cookie {
        domain: host.clone(),
        include_subdomains: false,
        path: default_cookie_path(request_path),
        secure: false,
        expires: None,
        name: name.to_string(),
        value: value.trim().to_string(),
        http_only: false,
    };

    let now = now_secs();
    for attribute in segments {
        let Some((key, value)) = attribute.split_once('=') else {
            match attribute.trim().to_ascii_lowercase().as_str() {
                "secure" => cookie.secure = true,
                "httponly" => cookie.http_only = true,
                _ => {}
            }
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "domain" => {
                let domain = value.trim_start_matches('.').to_ascii_lowercase();
                if domain.is_empty()
                    || !domain_matches(
                        &host,
                        &Cookie {
                            domain: domain.clone(),
                            include_subdomains: true,
                            path: "/".into(),
                            secure: false,
                            expires: None,
                            name: String::new(),
                            value: String::new(),
                            http_only: false,
                        },
                    )
                {
                    return None;
                }
                cookie.domain = domain;
                cookie.include_subdomains = true;
            }
            "path" => {
                if value.starts_with('/') {
                    cookie.path = value.to_string();
                }
            }
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "max-age" => {
                if let Ok(seconds) = value.parse::<i64>() {
                    cookie.expires = if seconds <= 0 {
                        Some(0)
                    } else {
                        Some(now.saturating_add(seconds as u64))
                    };
                }
            }
            "expires" => {
                if let Some(expiry) = parse_http_date(value) {
                    cookie.expires = Some(expiry);
                }
            }
            _ => {}
        }
    }

    Some(cookie)
}

/// RFC 6265 5.1.4 default-path algorithm.
fn default_cookie_path(request_path: &str) -> String {
    if !request_path.starts_with('/') {
        return "/".into();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(index) => request_path[..index].to_string(),
    }
}

/// Parse the `Expires` cookie attribute (RFC 1123, RFC 850, or asctime).
fn parse_http_date(value: &str) -> Option<u64> {
    let value = value.trim();
    let rest = value
        .split_once(',')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(value);
    let parts: Vec<&str> = rest.split_whitespace().collect();

    let parse = |day: &str, month: &str, year: &str, time: &str| -> Option<u64> {
        let day: u32 = day.parse().ok()?;
        let month = month_from(month)?;
        let mut year: i64 = year.parse().ok()?;
        if year < 100 {
            // RFC 850 two-digit years.
            year += if year < 70 { 2000 } else { 1900 };
        }
        let (hour, minute, second) = parse_hms(time)?;
        let days = days_from_civil(year, month, day);
        Some((days * 86_400 + (hour * 3_600 + minute * 60 + second) as i64).max(0) as u64)
    };

    // RFC 1123: 21 Oct 2015 07:28:00 GMT
    if parts.len() >= 4 {
        if let Some(date) = parse(parts[0], parts[1], parts[2], parts[3]) {
            return Some(date);
        }
        // RFC 850: 21-Oct-15 07:28:00 GMT
        if let Some((day, rest)) = parts[0].split_once('-') {
            if let Some((month, year)) = rest.split_once('-') {
                if let Some(date) = parse(day, month, year, parts[1]) {
                    return Some(date);
                }
            }
        }
    }
    // asctime: Oct 21 07:28:00 2015
    if parts.len() >= 4 {
        if let Some(date) = parse(parts[1], parts[0], parts[3], parts[2]) {
            return Some(date);
        }
    }
    None
}

fn parse_hms(value: &str) -> Option<(u32, u32, u32)> {
    let mut parts = value.split(':');
    let hour = parts.next()?.parse().ok()?;
    let minute = parts.next()?.parse().ok()?;
    let second = parts.next()?.parse().ok()?;
    Some((hour, minute, second))
}

fn month_from(value: &str) -> Option<u32> {
    match value.get(..3)?.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = month as i64;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netscape_parsing_includes_httponly_and_drops_expired() {
        let contents = "\
# Netscape HTTP Cookie File
# https://curl.se/docs/http-cookies.html
.example.com\tTRUE\t/\tFALSE\t0\tsession\t1
#HttpOnly_.example.com\tTRUE\t/media\tTRUE\t0\thttp_only\tsecret
example.com\tFALSE\t/\tFALSE\t1\texpired\tgone
malformed line
";
        let jar = CookieJar::from_netscape(contents);
        assert_eq!(jar.len(), 2);

        let header = jar
            .header_for("https://www.example.com/media/clip.mp4")
            .expect("cookies match");
        assert!(header.contains("session=1"));
        assert!(header.contains("http_only=secret"));
        assert!(!header.contains("expired"));
    }

    #[test]
    fn netscape_session_and_expiry_values() {
        let jar = CookieJar::from_netscape(
            "x.test\tFALSE\t/\tFALSE\t0\tsession\tyes\n\
             x.test\tFALSE\t/\tFALSE\t4102444800\tfuture\tyes",
        );
        assert_eq!(jar.cookies.len(), 2);
        assert!(jar
            .cookies
            .iter()
            .any(|c| c.name == "session" && c.expires.is_none()));
        assert!(jar
            .cookies
            .iter()
            .any(|c| c.name == "future" && c.expires.is_some()));
        assert!(jar
            .header_for("https://x.test/")
            .is_some_and(|h| h.contains("session=yes") && h.contains("future=yes")));
    }

    #[test]
    fn domain_matching_respects_leading_dot_and_host_only() {
        let jar = CookieJar::from_netscape(
            ".example.com\tTRUE\t/\tFALSE\t0\tparent\t1\n\
             example.com\tFALSE\t/\tFALSE\t0\thostonly\t1",
        );
        let sub = jar.header_for("https://sub.example.com/").unwrap();
        assert!(sub.contains("parent=1"));
        assert!(!sub.contains("hostonly=1"));

        let apex = jar.header_for("https://example.com/").unwrap();
        assert!(apex.contains("parent=1") && apex.contains("hostonly=1"));

        assert!(jar.header_for("https://notexample.com/").is_none());
        assert!(jar.header_for("https://example.com.evil.test/").is_none());
    }

    #[test]
    fn path_and_secure_matching() {
        let jar = CookieJar::from_netscape(
            "x.test\tFALSE\t/media\tFALSE\t0\tpath\t1\n\
             x.test\tFALSE\t/\tTRUE\t0\tsecure\t1",
        );

        let header = jar.header_for("https://x.test/media/clip.m3u8").unwrap();
        assert!(header.contains("path=1"));
        assert!(header.contains("secure=1"));

        // Path prefix must end on a segment boundary.
        assert!(!jar
            .header_for("https://x.test/mediax")
            .unwrap()
            .contains("path=1"));

        // Secure cookies are withheld from http.
        let http = jar.header_for("http://x.test/media/clip").unwrap();
        assert!(!http.contains("secure=1"));
        assert!(jar.header_for("http://x.test/other").is_none());
    }

    #[test]
    fn set_cookie_parsing_and_storage() {
        let cookie = parse_set_cookie(
            "https://www.example.com/a/b",
            "sid=abc; Domain=.Example.COM; Path=/a; Secure; HttpOnly; Max-Age=3600",
        )
        .expect("valid set-cookie");
        assert_eq!(cookie.domain, "example.com");
        assert!(cookie.include_subdomains);
        assert_eq!(cookie.path, "/a");
        assert!(cookie.secure);
        assert!(cookie.http_only);
        assert!(cookie.expires.is_some_and(|expiry| expiry > now_secs()));

        let mut jar = CookieJar::new();
        jar.store_set_cookie(
            "https://www.example.com/a/b",
            "sid=abc; Domain=.example.com; Path=/a",
        );
        assert!(jar
            .header_for("https://sub.example.com/a/child")
            .is_some_and(|header| header == "sid=abc"));
        // Secure attribute was absent in the stored copy.
        assert!(jar.header_for("http://sub.example.com/a/child").is_some());
    }

    #[test]
    fn set_cookie_default_path_and_expires() {
        let cookie = parse_set_cookie(
            "https://x.test/deep/path/page",
            "token=t; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
        )
        .expect("valid set-cookie");
        assert_eq!(cookie.path, "/deep/path");
        assert_eq!(cookie.domain, "x.test");
        assert!(cookie.is_expired(now_secs()));
    }

    #[test]
    fn set_cookie_replacement_and_deletion() {
        let mut jar = CookieJar::new();
        jar.store_set_cookie("https://x.test/", "sid=one; Path=/");
        jar.store_set_cookie("https://x.test/", "sid=two; Path=/");
        assert_eq!(jar.len(), 1);
        assert_eq!(
            jar.header_for("https://x.test/").as_deref(),
            Some("sid=two")
        );

        jar.store_set_cookie("https://x.test/", "sid=gone; Path=/; Max-Age=0");
        assert!(jar.header_for("https://x.test/").is_none());
    }

    #[test]
    fn set_cookie_rejects_foreign_domain() {
        assert!(parse_set_cookie("https://x.test/", "a=1; Domain=other.test").is_none());
    }

    #[test]
    fn http_date_epoch_is_stable() {
        // 2015-10-21T07:28:00Z
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
    }
}
