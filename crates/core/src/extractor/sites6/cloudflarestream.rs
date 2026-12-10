//! Cloudflare Stream.
//!
//! Ported from `yt_dlp/extractor/cloudflarestream.py`
//! (`CloudflareStreamIE._real_extract`): the video ID is either a 32-character
//! hex string or a signed JWT whose payload `sub` claim is the ID. Both the HLS
//! (`manifest/video.m3u8`) and DASH (`manifest/video.mpd`) manifests live under
//! `https://{domain}/{path_id}/`, and the poster is
//! `https://{domain}/{path_id}/thumbnails/thumbnail.jpg`.
//!
//! Upstream expands both manifests into renditions. This port emits each
//! manifest as one format; the engine's manifest reader expands them at
//! download time.

use serde_json::Value;

use crate::extractor::sites::path_segments;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::base64url_decode;

const DOMAINS: [&str; 3] = [
    "cloudflarestream.com",
    "videodelivery.net",
    "bytehighway.net",
];

/// A parsed Cloudflare Stream URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The real video ID (`sub` for a signed URL).
    pub id: String,
    /// The ID as it appears in the URL, used to build manifest URLs.
    pub path_id: String,
    pub domain: String,
    /// `true` when the URL carried a JWT rather than a plain ID.
    pub signed: bool,
}

/// Parse a Cloudflare Stream URL.
pub fn parse_url(input: &str) -> Option<Target> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();

    let domain = DOMAINS
        .iter()
        .find(|domain| host == **domain || host.ends_with(&format!(".{domain}")))?;

    // Embed form: `/embed/<player>.js?video=<id>` on the `embed.`, `watch.`,
    // `iframe.` and `customer-*.` subdomains.
    let subdomain_ok = host.starts_with("embed.")
        || host.starts_with("customer-")
        || host.starts_with("watch.")
        || host.starts_with("iframe.");
    let raw_id = if subdomain_ok && parsed.path().contains("/embed/") {
        parsed
            .query_pairs()
            .find(|(key, _)| key == "video")
            .map(|(_, value)| value.into_owned())?
    } else {
        path_segments(&parsed).first()?.clone()
    };

    let decoded = crate::extractor::sites3::percent_decode(&raw_id);
    if !valid_id(&decoded) {
        return None;
    }
    let signed = decoded.starts_with("eyJ");
    let id = if signed {
        jwt_subject(&decoded)?
    } else {
        decoded.clone()
    };
    Some(Target {
        id,
        path_id: decoded,
        domain: (*domain).to_string(),
        signed,
    })
}

fn valid_id(id: &str) -> bool {
    let hex = id.len() == 32 && id.chars().all(|ch| ch.is_ascii_hexdigit());
    let jwt = id.starts_with("eyJ") && id.matches('.').count() == 2 && id.len() > 16;
    hex || jwt
}

/// Decode the `sub` claim of a JWT payload.
pub fn jwt_subject(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64url_decode(payload)?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("sub")
        .and_then(Value::as_str)
        .filter(|sub| !sub.is_empty())
        .map(str::to_string)
}

/// Effective manifest domain: only `bytehighway.net` keeps its own host.
pub fn manifest_domain(domain: &str) -> &str {
    if domain == "bytehighway.net" {
        domain
    } else {
        "cloudflarestream.com"
    }
}

/// Build the info dict for a parsed target.
pub fn build_info(target: &Target, webpage_url: &str) -> Info {
    let domain = manifest_domain(&target.domain);
    let base = format!("https://{domain}/{}/", target.path_id);
    let manifest = format!("{base}manifest/video.");

    let mut info = Info::new("cloudflarestream", webpage_url);
    info.id = target.id.clone();
    info.title = target.id.clone();
    info.thumbnail = Some(format!("{base}thumbnails/thumbnail.jpg"));
    info.ext = Some("mp4".into());
    info.formats = vec![
        Format {
            format_id: "hls".into(),
            url: format!("{manifest}m3u8"),
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            ..Default::default()
        },
        Format {
            format_id: "dash".into(),
            url: format!("{manifest}mpd"),
            ext: "mp4".into(),
            protocol: "http_dash_segments".into(),
            ..Default::default()
        },
    ];
    info
}

pub struct CloudflareStreamExtractor;

impl Extractor for CloudflareStreamExtractor {
    fn key(&self) -> &'static str {
        "cloudflarestream"
    }

    fn suitable(&self, url: &str) -> bool {
        parse_url(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target = parse_url(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Cloudflare Stream URL: {url}")))?;
        ctx.log(format!(
            "Cloudflare Stream id {} on {}",
            target.id, target.domain
        ));
        Ok(build_info(&target, url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_matrix() {
        let plain = parse_url(
            "https://embed.cloudflarestream.com/embed/we4g.fla9.latest.js?video=31c9291ab41fac05471db4e73aa11717",
        )
        .expect("embed url");
        assert_eq!(plain.id, "31c9291ab41fac05471db4e73aa11717");
        assert_eq!(plain.domain, "cloudflarestream.com");
        assert!(!plain.signed);

        let watch = parse_url(
            "https://watch.cloudflarestream.com/embed/sdk-iframe-integration.fla9.latest.js?video=0e8e040aec776862e1d632a699edf59e",
        )
        .expect("watch embed");
        assert_eq!(watch.id, "0e8e040aec776862e1d632a699edf59e");

        let bare =
            parse_url("https://watch.cloudflarestream.com/9df17203414fd1db3e3ed74abbe936c1/iframe")
                .expect("bare id");
        assert_eq!(bare.id, "9df17203414fd1db3e3ed74abbe936c1");

        let videodelivery = parse_url(
            "https://embed.videodelivery.net/embed/r4xu.fla9.latest.js?video=81d80727f3022488598f68d323c1ad5e",
        )
        .expect("videodelivery");
        assert_eq!(
            manifest_domain(&videodelivery.domain),
            "cloudflarestream.com"
        );

        let customer = parse_url(
            "https://customer-aw5py76sw8wyqzmh.cloudflarestream.com/2463f6d3e06fa29710a337f5f5389fd8/iframe",
        )
        .expect("customer subdomain");
        assert_eq!(customer.id, "2463f6d3e06fa29710a337f5f5389fd8");

        assert!(parse_url(
            "https://cloudflarestream.com/31c9291ab41fac05471db4e73aa11717/manifest/video.mpd"
        )
        .is_some());
        assert!(parse_url("https://example.com/31c9291ab41fac05471db4e73aa11717").is_none());
        assert!(parse_url("https://watch.cloudflarestream.com/not-an-id").is_none());
    }

    #[test]
    fn jwt_payload_names_the_video() {
        let payload = "eyJzdWIiOiI4OGQ0MTA4YTM2NDIwNzNlYWJhYTFmODdkYTE4MmQyNjMifQ";
        let token = format!("eyJhbGciOiJub25lIn0.{payload}.sig");
        assert_eq!(
            jwt_subject(&token).as_deref(),
            Some("88d4108a3642073eabaa1f87da182d263")
        );
        assert_eq!(jwt_subject("not.a.jwt"), None);
    }

    #[test]
    fn builds_manifest_and_thumbnail() {
        let target = Target {
            id: "31c9291ab41fac05471db4e73aa11717".into(),
            path_id: "31c9291ab41fac05471db4e73aa11717".into(),
            domain: "cloudflarestream.com".into(),
            signed: false,
        };
        let info = build_info(
            &target,
            "https://watch.cloudflarestream.com/31c9291ab41fac05471db4e73aa11717",
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cloudflarestream.com/31c9291ab41fac05471db4e73aa11717/thumbnails/thumbnail.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(
            info.formats[0].url,
            "https://cloudflarestream.com/31c9291ab41fac05471db4e73aa11717/manifest/video.m3u8"
        );
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[1].protocol, "http_dash_segments");
    }
}
