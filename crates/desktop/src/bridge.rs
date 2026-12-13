//! Localhost bridge for the browser extension.
//!
//! The popup cannot talk to a desktop process directly, so the console serves
//! a tiny JSON API on loopback. It is intentionally narrow:
//!
//! - `GET  /health`   liveness and queue counters
//! - `POST /probe`    extract a URL and return its formats
//! - `POST /enqueue`  resolve a selector and add the job to the real queue
//!
//! Security: bind loopback only, require an extension `Origin`
//! (`chrome-extension://` or `moz-extension://`), and require the
//! `X-Ytdlp-Bridge` header on POST so a plain web page cannot submit a form.
//! Requests without an Origin are allowed for `curl` and local diagnostics.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use ytdlp_core::download::DownloadOptions;
use ytdlp_core::model::{human_bytes, Info};
use ytdlp_core::queue::DownloadQueue;
use ytdlp_core::{resolve, Format};

pub const DEFAULT_PORT: u16 = 8765;
const CACHE_TTL: Duration = Duration::from_secs(600);
const MAX_BODY: u64 = 1 << 20;

pub struct BridgeHandle {
    pub port: u16,
    pub wake: Arc<AtomicU64>,
}

struct Shared {
    queue: Arc<DownloadQueue>,
    out_dir: PathBuf,
    template: String,
    wake: Arc<AtomicU64>,
    cache: Mutex<HashMap<String, (Instant, Info)>>,
}

pub fn start(
    queue: Arc<DownloadQueue>,
    out_dir: PathBuf,
    template: String,
) -> Result<BridgeHandle, String> {
    let port = std::env::var("YTDLP_RS_BRIDGE_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);
    let server = Server::http(("127.0.0.1", port)).map_err(|err| err.to_string())?;
    let wake = Arc::new(AtomicU64::new(0));
    let shared = Arc::new(Shared {
        queue,
        out_dir,
        template,
        wake: Arc::clone(&wake),
        cache: Mutex::new(HashMap::new()),
    });

    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || handle(request, shared));
        }
    });

    Ok(BridgeHandle { port, wake })
}

fn handle(request: Request, shared: Arc<Shared>) {
    let origin = origin_of(&request);
    if let Some(origin_value) = origin.as_deref() {
        if !origin_allowed(origin_value) {
            respond(
                request,
                403,
                r#"{"ok":false,"error":"origin not allowed"}"#.to_string(),
                origin.as_deref(),
            );
            return;
        }
    }

    let method = request.method().clone();
    let path = request.url().to_string();
    if method == Method::Options {
        respond(request, 204, String::new(), origin.as_deref());
        return;
    }
    if method == Method::Post && !has_header(&request, "X-Ytdlp-Bridge") {
        respond(
            request,
            403,
            r#"{"ok":false,"error":"missing X-Ytdlp-Bridge header"}"#.to_string(),
            origin.as_deref(),
        );
        return;
    }

    match (&method, path.as_str()) {
        (Method::Get, "/health") => health(request, &shared, origin.as_deref()),
        (Method::Post, "/probe") => probe(request, &shared, origin.as_deref()),
        (Method::Post, "/enqueue") => enqueue(request, &shared, origin.as_deref()),
        _ => respond(
            request,
            404,
            r#"{"ok":false,"error":"not found"}"#.to_string(),
            origin.as_deref(),
        ),
    }
}

fn health(request: Request, shared: &Shared, origin: Option<&str>) {
    let body = serde_json::json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "active": shared.queue.active_count(),
        "max_parallel": shared.queue.max_parallel(),
    });
    respond(request, 200, body.to_string(), origin);
}

#[derive(Deserialize)]
struct ProbeBody {
    url: String,
}

fn probe(mut request: Request, shared: &Shared, origin: Option<&str>) {
    let body: ProbeBody = match read_json(&mut request) {
        Ok(body) => body,
        Err(error) => {
            respond(request, 400, error_body(&error), origin);
            return;
        }
    };
    let url = body.url.trim().to_string();
    if !is_http(&url) {
        respond(
            request,
            400,
            error_body("url must start with http:// or https://"),
            origin,
        );
        return;
    }
    match ytdlp_core::extract(&url) {
        Ok(info) => {
            if let Ok(mut cache) = shared.cache.lock() {
                cache.insert(url.clone(), (Instant::now(), info.clone()));
            }
            let view = InfoView::new(&url, &info);
            match serde_json::to_string(&view) {
                Ok(body) => respond(request, 200, body, origin),
                Err(error) => respond(request, 500, error_body(&error.to_string()), origin),
            }
        }
        Err(error) => respond(request, 502, error_body(&error.to_string()), origin),
    }
}

#[derive(Deserialize)]
struct EnqueueBody {
    url: String,
    selector: Option<String>,
}

fn enqueue(mut request: Request, shared: &Shared, origin: Option<&str>) {
    let body: EnqueueBody = match read_json(&mut request) {
        Ok(body) => body,
        Err(error) => {
            respond(request, 400, error_body(&error), origin);
            return;
        }
    };
    let url = body.url.trim().to_string();
    if !is_http(&url) {
        respond(
            request,
            400,
            error_body("url must start with http:// or https://"),
            origin,
        );
        return;
    }
    let selector = body
        .selector
        .filter(|selector| !selector.trim().is_empty())
        .unwrap_or_else(|| "bv*+ba/b".to_string());

    let cached = shared
        .cache
        .lock()
        .ok()
        .and_then(|cache| cache.get(&url).cloned())
        .filter(|(at, _)| at.elapsed() < CACHE_TTL)
        .map(|(_, info)| info);
    let info = match cached {
        Some(info) => info,
        None => match ytdlp_core::extract(&url) {
            Ok(info) => info,
            Err(error) => {
                respond(request, 502, error_body(&error.to_string()), origin);
                return;
            }
        },
    };
    // Old extensions and hand-written clients can send a bare video id.
    // Repair it before resolving so the job always carries audio.
    let selector = ytdlp_core::ensure_audio(&info, &selector);
    let selection = match resolve(&info, &selector) {
        Ok(selection) => selection,
        Err(error) => {
            respond(request, 400, error_body(&error.to_string()), origin);
            return;
        }
    };
    let title = info.title.clone();
    let format_id = selection.format_id.clone();
    let summary = selection.summary();
    let id = shared.queue.enqueue(
        info,
        selection,
        shared.out_dir.clone(),
        shared.template.clone(),
        DownloadOptions::default(),
    );
    shared.wake.fetch_add(1, Ordering::Relaxed);
    let body = serde_json::json!({
        "ok": true,
        "id": id,
        "title": title,
        "format_id": format_id,
        "selector": selector,
        "summary": summary,
    });
    respond(request, 200, body.to_string(), origin);
}

#[derive(Serialize)]
struct InfoView {
    ok: bool,
    url: String,
    title: String,
    id: String,
    uploader: Option<String>,
    duration: Option<f64>,
    duration_label: Option<String>,
    thumbnail: Option<String>,
    extractor: String,
    formats: Vec<FormatView>,
}

impl InfoView {
    fn new(url: &str, info: &Info) -> Self {
        Self {
            ok: true,
            url: url.to_string(),
            title: info.title.clone(),
            id: info.id.clone(),
            uploader: info.uploader.clone(),
            duration: info.duration,
            duration_label: info.duration_label(),
            thumbnail: info.thumbnail.clone(),
            extractor: info.extractor_key.clone(),
            formats: info.formats.iter().map(FormatView::new).collect(),
        }
    }
}

#[derive(Serialize)]
struct FormatView {
    format_id: String,
    ext: String,
    protocol: String,
    resolution: Option<String>,
    height: Option<u32>,
    width: Option<u32>,
    fps: Option<f32>,
    codecs: String,
    vcodec: Option<String>,
    acodec: Option<String>,
    filesize: Option<u64>,
    filesize_label: Option<String>,
    tbr: Option<f64>,
    abr: Option<f64>,
    note: Option<String>,
    language: Option<String>,
}

impl FormatView {
    fn new(format: &Format) -> Self {
        let size = format.filesize.or(format.filesize_approx);
        Self {
            format_id: format.format_id.clone(),
            ext: format.ext.clone(),
            protocol: format.protocol.clone(),
            resolution: format.resolution(),
            height: format.height,
            width: format.width,
            fps: format.fps,
            codecs: format.codecs_label(),
            vcodec: format.vcodec.clone(),
            acodec: format.acodec.clone(),
            filesize: size,
            filesize_label: size.map(human_bytes),
            tbr: format.tbr,
            abr: format.abr,
            note: format.format_note.clone(),
            language: format.language.clone(),
        }
    }
}

fn read_json<T: DeserializeOwned>(request: &mut Request) -> Result<T, String> {
    let mut body = String::new();
    request
        .as_reader()
        .take(MAX_BODY)
        .read_to_string(&mut body)
        .map_err(|err| err.to_string())?;
    serde_json::from_str(&body).map_err(|err| err.to_string())
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn origin_of(request: &Request) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Origin"))
        .map(|header| header.value.as_str().to_string())
}

fn origin_allowed(origin: &str) -> bool {
    origin.starts_with("chrome-extension://") || origin.starts_with("moz-extension://")
}

fn has_header(request: &Request, name: &str) -> bool {
    request
        .headers()
        .iter()
        .any(|header| header.field.to_string().eq_ignore_ascii_case(name))
}

fn error_body(error: &str) -> String {
    serde_json::json!({ "ok": false, "error": error }).to_string()
}

fn respond(request: Request, status: u16, body: String, origin: Option<&str>) {
    let mut response = Response::from_string(body).with_status_code(StatusCode(status));
    for header in cors_headers(origin) {
        response.add_header(header);
    }
    let _ = request.respond(response);
}

fn cors_headers(origin: Option<&str>) -> Vec<Header> {
    let mut headers = vec![
        Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap(),
        Header::from_bytes("Cache-Control", "no-store").unwrap(),
        Header::from_bytes("Access-Control-Allow-Methods", "GET, POST, OPTIONS").unwrap(),
        Header::from_bytes(
            "Access-Control-Allow-Headers",
            "content-type, x-ytdlp-bridge",
        )
        .unwrap(),
        Header::from_bytes("Access-Control-Max-Age", "600").unwrap(),
        Header::from_bytes("Vary", "Origin").unwrap(),
    ];
    let allowed = origin.unwrap_or("*");
    headers.push(Header::from_bytes("Access-Control-Allow-Origin", allowed).unwrap());
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_origins_are_allowed() {
        assert!(origin_allowed("chrome-extension://abcdefghijklmnop"));
        assert!(origin_allowed("moz-extension://1234-5678"));
        assert!(!origin_allowed("https://evil.example"));
        assert!(!origin_allowed("http://localhost:3000"));
        assert!(!origin_allowed("null"));
    }

    #[test]
    fn only_http_urls_are_accepted() {
        assert!(is_http("http://127.0.0.1/a.mp4"));
        assert!(is_http("https://example.test/v"));
        assert!(!is_http("file:///etc/passwd"));
        assert!(!is_http("javascript:alert(1)"));
    }
}
