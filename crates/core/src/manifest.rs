//! HLS (`.m3u8`) and DASH (`.mpd`) manifest parsing and segment planning.
//!
//! yt-dlp exposes these as the `m3u8_native` and `http_dash_segments`
//! protocols. The downloader assembles the fragments itself (init segment
//! first, then media segments) so the engine keeps a single sequential output
//! file instead of shelling out to ffmpeg for every playlist.
//!
//! Both formats are parsed by hand — line scanning for HLS and regex element
//! extraction for DASH — so no XML/playlist dependency is added.
//!
//! Out of scope (reported as errors, never silently ignored): HLS AES-128 /
//! SAMPLE-AES encryption, low-latency HLS parts, DASH DRM
//! (`ContentProtection`), live/dynamic DASH and `SegmentTimeline` without a
//! fixed duration.

use std::collections::HashMap;

use once_cell::sync::Lazy;
use regex::Regex;
use url::Url;

use crate::Error;

// ---------------------------------------------------------------------------
// Shared segment model
// ---------------------------------------------------------------------------

/// HTTP `Range` window for a manifest fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: u64,
    pub length: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    /// `#EXT-X-MAP` / DASH `Initialization` fragment, written before media.
    Init,
    Media,
}

/// One fragment of a manifest stream, with an absolute URL.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub url: String,
    pub byte_range: Option<ByteRange>,
    pub duration: Option<f64>,
    pub sequence: u64,
    pub kind: SegmentKind,
}

// ---------------------------------------------------------------------------
// HLS
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Variant {
    /// Absolute URL of the variant's media playlist.
    pub uri: String,
    pub bandwidth: Option<u64>,
    pub average_bandwidth: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub frame_rate: Option<f64>,
}

impl Variant {
    /// Bandwidth used for ranking: `AVERAGE-BANDWIDTH` is a better estimate
    /// when present, otherwise `BANDWIDTH` (matching yt-dlp's preference).
    pub fn effective_bandwidth(&self) -> u64 {
        self.average_bandwidth.or(self.bandwidth).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HlsMediaPlaylist {
    /// Init and media fragments in playback order.
    pub segments: Vec<Segment>,
    pub target_duration: Option<f64>,
    pub media_sequence: u64,
    pub end_list: bool,
}

impl HlsMediaPlaylist {
    pub fn total_duration(&self) -> f64 {
        self.segments
            .iter()
            .filter(|segment| segment.kind == SegmentKind::Media)
            .filter_map(|segment| segment.duration)
            .sum()
    }

    pub fn media_segments(&self) -> impl Iterator<Item = &Segment> {
        self.segments
            .iter()
            .filter(|segment| segment.kind == SegmentKind::Media)
    }
}

/// A parsed HLS playlist: variant list from a master, or a media playlist.
#[derive(Debug, Clone, PartialEq)]
pub enum HlsPlaylist {
    Master(Vec<Variant>),
    Media(HlsMediaPlaylist),
}

/// Pick the highest-bandwidth variant (ties broken by resolution).
pub fn best_variant(variants: &[Variant]) -> Option<&Variant> {
    variants.iter().max_by_key(|variant| {
        (
            variant.effective_bandwidth(),
            variant.height.unwrap_or(0),
            variant.width.unwrap_or(0),
        )
    })
}

/// Pick the highest-bandwidth variant accepted by `predicate`.
///
/// This is the hook the CLI uses for `-f` style variant selection, e.g.
/// `|variant| variant.height.map_or(false, |h| h <= 1080)`.
pub fn select_variant<'a>(
    variants: &'a [Variant],
    predicate: impl Fn(&Variant) -> bool,
) -> Option<&'a Variant> {
    variants
        .iter()
        .filter(|variant| predicate(variant))
        .max_by_key(|variant| {
            (
                variant.effective_bandwidth(),
                variant.height.unwrap_or(0),
                variant.width.unwrap_or(0),
            )
        })
}

/// Resolve a possibly-relative manifest reference against an absolute base URL.
pub fn resolve_url(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.is_empty() {
        return base.to_string();
    }
    if let Ok(absolute) = Url::parse(reference) {
        return absolute.to_string();
    }
    match Url::parse(base) {
        Ok(base) => base
            .join(reference)
            .map(|url| url.to_string())
            .unwrap_or_else(|_| reference.to_string()),
        Err(_) => reference.to_string(),
    }
}

fn parse_hls_attributes(input: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut field = String::new();
    let mut quoted = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                field.push(ch);
            }
            ',' if !quoted => {
                push_hls_attribute(&field, &mut out);
                field.clear();
            }
            c => field.push(c),
        }
    }
    push_hls_attribute(&field, &mut out);
    out
}

fn push_hls_attribute(field: &str, out: &mut HashMap<String, String>) {
    let field = field.trim();
    if field.is_empty() {
        return;
    }
    if let Some((name, value)) = field.split_once('=') {
        out.insert(
            name.trim().to_ascii_uppercase(),
            value.trim().trim_matches('"').to_string(),
        );
    }
}

/// `n[@offset]`, where the offset is optional (HLS BYTERANGE).
fn parse_byte_range(value: &str) -> Option<(u64, Option<u64>)> {
    let value = value.trim().trim_matches('"');
    let (length, offset) = match value.split_once('@') {
        Some((length, offset)) => (
            length.trim().parse::<u64>().ok()?,
            Some(offset.trim().parse::<u64>().ok()?),
        ),
        None => (value.parse::<u64>().ok()?, None),
    };
    Some((length, offset))
}

fn parse_resolution(value: &str) -> Option<(u32, u32)> {
    let (width, height) = value.trim().trim_matches('"').split_once('x')?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

/// Parse a master playlist into its variants.
pub fn parse_master(text: &str, base_url: &str) -> Result<Vec<Variant>, Error> {
    let mut variants = Vec::new();
    let mut pending: Option<Variant> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_hls_attributes(rest);
            let mut variant = Variant {
                bandwidth: attrs.get("BANDWIDTH").and_then(|v| v.parse().ok()),
                average_bandwidth: attrs.get("AVERAGE-BANDWIDTH").and_then(|v| v.parse().ok()),
                codecs: attrs.get("CODECS").cloned(),
                frame_rate: attrs.get("FRAME-RATE").and_then(|v| v.parse().ok()),
                ..Default::default()
            };
            if let Some(resolution) = attrs.get("RESOLUTION").and_then(|v| parse_resolution(v)) {
                variant.width = Some(resolution.0);
                variant.height = Some(resolution.1);
            }
            pending = Some(variant);
        } else if line.starts_with('#') {
            // Tags (`#EXT-X-MEDIA`, `#EXT-X-I-FRAME-STREAM-INF`, ...) are not
            // variant URIs. Alternate audio/video renditions are out of scope.
            continue;
        } else if let Some(mut variant) = pending.take() {
            variant.uri = resolve_url(base_url, line);
            variants.push(variant);
        }
    }

    if variants.is_empty() {
        return Err(Error::Manifest(
            "HLS master playlist has no usable #EXT-X-STREAM-INF variants".into(),
        ));
    }
    Ok(variants)
}

/// Parse a media playlist (segments, init map, byte ranges).
pub fn parse_media(text: &str, base_url: &str) -> Result<HlsMediaPlaylist, Error> {
    let mut playlist = HlsMediaPlaylist::default();
    let mut next_duration: Option<f64> = None;
    let mut next_range: Option<(u64, Option<u64>)> = None;
    let mut last_range_end: Option<(String, u64)> = None;
    let mut pending_map: Option<Segment> = None;
    let mut media_index: u64 = 0;
    let mut media_sequence: u64 = 0;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            playlist.target_duration = rest.trim().parse().ok();
        } else if line == "#EXT-X-ENDLIST" {
            playlist.end_list = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_hls_attributes(rest);
            match attrs
                .get("METHOD")
                .map(|method| method.to_ascii_uppercase())
                .as_deref()
            {
                Some("NONE") => {}
                Some("AES-128") => {
                    return Err(Error::Manifest(
                        "HLS AES-128 encryption is not supported; encrypted streams are out of scope"
                            .into(),
                    ));
                }
                Some(other) => {
                    return Err(Error::Manifest(format!(
                        "HLS encryption METHOD={other} is not supported (only clear streams are)"
                    )));
                }
                None => {}
            }
        } else if line.starts_with("#EXT-X-PART:")
            || line.starts_with("#EXT-X-PART-INF:")
            || line.starts_with("#EXT-X-PRELOAD-HINT:")
        {
            return Err(Error::Manifest(
                "low-latency HLS (#EXT-X-PART) is not supported; use the full segments".into(),
            ));
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            next_duration = rest
                .split(',')
                .next()
                .and_then(|value| value.trim().parse::<f64>().ok());
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            next_range = parse_byte_range(rest);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_hls_attributes(rest);
            let Some(uri) = attrs.get("URI").filter(|uri| !uri.is_empty()) else {
                continue;
            };
            let byte_range = attrs
                .get("BYTERANGE")
                .and_then(|value| parse_byte_range(value))
                .map(|(length, offset)| ByteRange {
                    offset: offset.unwrap_or(0),
                    length: Some(length),
                });
            pending_map = Some(Segment {
                url: resolve_url(base_url, uri),
                byte_range,
                duration: None,
                sequence: 0,
                kind: SegmentKind::Init,
            });
        } else if line.starts_with('#') {
            continue;
        } else {
            // A URI line.
            let url = resolve_url(base_url, line);
            let byte_range = next_range.take().map(|(length, offset)| {
                let offset = offset.unwrap_or_else(|| {
                    last_range_end
                        .as_ref()
                        .filter(|(previous, _)| *previous == url)
                        .map(|(_, end)| *end)
                        .unwrap_or(0)
                });
                last_range_end = Some((url.clone(), offset + length));
                ByteRange {
                    offset,
                    length: Some(length),
                }
            });
            if let Some(init) = pending_map.take() {
                playlist.segments.push(init);
            }
            playlist.segments.push(Segment {
                url,
                byte_range,
                duration: next_duration.take(),
                sequence: media_sequence + media_index,
                kind: SegmentKind::Media,
            });
            media_index += 1;
        }
    }

    playlist.media_sequence = media_sequence;
    if playlist.segments.is_empty() {
        return Err(Error::Manifest(
            "HLS media playlist has no segments (encrypted or non-VOD playlist?)".into(),
        ));
    }
    Ok(playlist)
}

/// Parse either playlist flavour, dispatching on `#EXT-X-STREAM-INF`.
pub fn parse_hls(text: &str, base_url: &str) -> Result<HlsPlaylist, Error> {
    if text.contains("#EXT-X-STREAM-INF") {
        parse_master(text, base_url).map(HlsPlaylist::Master)
    } else {
        parse_media(text, base_url).map(HlsPlaylist::Media)
    }
}

/// True when `text` looks like an HLS playlist rather than an MPD.
pub fn looks_like_hls(text: &str) -> bool {
    text.trim_start().starts_with("#EXTM3U")
        || text.contains("#EXTINF")
        || text.contains("#EXT-X-STREAM-INF")
        || text.contains("#EXT-X-TARGETDURATION")
}

// ---------------------------------------------------------------------------
// DASH
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashManifest {
    pub duration: Option<f64>,
    pub periods: Vec<DashPeriod>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashPeriod {
    pub start: f64,
    pub duration: Option<f64>,
    pub adaptation_sets: Vec<DashAdaptationSet>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashAdaptationSet {
    pub kind: MediaKind,
    pub mime_type: Option<String>,
    pub representations: Vec<DashRepresentation>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashRepresentation {
    pub id: String,
    pub bandwidth: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub mime_type: Option<String>,
    /// Absolute init-segment URL, when the representation declares one.
    pub init: Option<Segment>,
    /// Media fragments in playback order (absolute URLs).
    pub segments: Vec<Segment>,
}

impl DashManifest {
    pub fn representations(&self, kind: MediaKind) -> Vec<&DashRepresentation> {
        self.periods
            .iter()
            .flat_map(|period| period.adaptation_sets.iter())
            .filter(|set| set.kind == kind)
            .flat_map(|set| set.representations.iter())
            .collect()
    }

    fn rank(representation: &DashRepresentation) -> (u64, u32, u32) {
        (
            representation.bandwidth.unwrap_or(0),
            representation.height.unwrap_or(0),
            representation.width.unwrap_or(0),
        )
    }

    /// Highest-bandwidth representation of `kind` (height breaks ties).
    pub fn best(&self, kind: MediaKind) -> Option<&DashRepresentation> {
        self.representations(kind)
            .into_iter()
            .max_by_key(|representation| Self::rank(representation))
    }

    /// Highest-bandwidth representation accepted by `predicate`.
    pub fn best_matching(
        &self,
        kind: MediaKind,
        predicate: impl Fn(&DashRepresentation) -> bool,
    ) -> Option<&DashRepresentation> {
        self.representations(kind)
            .into_iter()
            .filter(|representation| predicate(representation))
            .max_by_key(|representation| Self::rank(representation))
    }

    /// First representation (any kind) accepted by `predicate`.
    pub fn find_representation(
        &self,
        predicate: impl Fn(&DashRepresentation) -> bool,
    ) -> Option<&DashRepresentation> {
        self.periods
            .iter()
            .flat_map(|period| period.adaptation_sets.iter())
            .flat_map(|set| set.representations.iter())
            .find(|representation| predicate(representation))
    }
}

struct Element {
    attrs: HashMap<String, String>,
    body: Option<String>,
}

static XML_ATTRIBUTE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"([\w:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("xml attribute regex")
});

static TEMPLATE_VARIABLE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\$(RepresentationID|Number|Bandwidth|Time)(?:%0(\d+)d)?\$")
        .expect("dash template regex")
});

fn parse_xml_attributes(tag: &str) -> HashMap<String, String> {
    XML_ATTRIBUTE
        .captures_iter(tag)
        .map(|captures| {
            let value = captures
                .get(2)
                .or_else(|| captures.get(3))
                .map(|value| value.as_str())
                .unwrap_or("");
            (captures[1].to_string(), value.to_string())
        })
        .collect()
}

/// Extract every `name` element (self-closing or paired) in `text`.
fn elements(text: &str, name: &str) -> Vec<Element> {
    let pattern = format!(r"(?s)<{name}\b([^>]*?)(?:/>|>(.*?)</{name}\s*>)");
    let Ok(regex) = Regex::new(&pattern) else {
        return Vec::new();
    };
    regex
        .captures_iter(text)
        .map(|captures| Element {
            attrs: parse_xml_attributes(captures.get(1).map(|m| m.as_str()).unwrap_or("")),
            body: captures.get(2).map(|m| m.as_str().to_string()),
        })
        .collect()
}

/// Only the part of `body` that precedes the first `child_tag`, i.e. the
/// attributes/elements owned by this level rather than nested children.
fn scope_head<'a>(body: &'a str, child_tag: &str) -> &'a str {
    match body.find(&format!("<{child_tag}")) {
        Some(index) => &body[..index],
        None => body,
    }
}

fn base_url_in(scope: &str) -> Option<String> {
    elements(scope, "BaseURL")
        .into_iter()
        .find_map(|element| element.body)
        .map(|body| body.trim().to_string())
        .filter(|body| !body.is_empty())
}

/// Parse an ISO-8601 duration such as `PT1H2M3.5S` into seconds.
pub fn parse_iso8601_duration(value: &str) -> Option<f64> {
    let value = value.trim();
    let rest = value.strip_prefix('P')?;
    let (date, time) = match rest.split_once('T') {
        Some((date, time)) => (date, time),
        None => (rest, ""),
    };

    let mut total = 0.0f64;
    let mut number = String::new();
    for (part, unit_seconds) in [(date, false), (time, true)] {
        let _ = unit_seconds;
        for ch in part.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                number.push(ch);
                continue;
            }
            let Ok(amount) = number.parse::<f64>() else {
                number.clear();
                continue;
            };
            let seconds = match ch {
                'Y' => amount * 365.0 * 86_400.0,
                'M' if !unit_seconds => amount * 30.0 * 86_400.0,
                'W' => amount * 7.0 * 86_400.0,
                'D' => amount * 86_400.0,
                'H' => amount * 3_600.0,
                'M' => amount * 60.0,
                'S' => amount,
                _ => 0.0,
            };
            total += seconds;
            number.clear();
        }
    }
    Some(total)
}

/// Parse a DASH `range="start-end"` attribute into a [`ByteRange`].
fn parse_dash_range(value: &str) -> Option<ByteRange> {
    let value = value.trim();
    let (start, end) = value.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    Some(ByteRange {
        offset: start,
        length: Some(end.saturating_sub(start).saturating_add(1)),
    })
}

/// Parse a `#EXT-X-MAP`-provided (or DASH) init element.
fn initialization(scope: &str, base: &str) -> Option<Segment> {
    let element = elements(scope, "Initialization").into_iter().next()?;
    let url = element
        .attrs
        .get("sourceURL")
        .filter(|url| !url.is_empty())
        .map(|url| resolve_url(base, url))
        .unwrap_or_else(|| base.to_string());
    let byte_range = element
        .attrs
        .get("range")
        .and_then(|range| parse_dash_range(range));
    Some(Segment {
        url,
        byte_range,
        duration: None,
        sequence: 0,
        kind: SegmentKind::Init,
    })
}

#[derive(Debug, Clone, Default)]
struct SegmentTemplate {
    timescale: Option<u64>,
    duration: Option<u64>,
    start_number: Option<u64>,
    end_number: Option<u64>,
    media: Option<String>,
    initialization: Option<String>,
    presentation_time_offset: Option<u64>,
}

impl SegmentTemplate {
    fn overlay(self, child: SegmentTemplate) -> SegmentTemplate {
        SegmentTemplate {
            timescale: child.timescale.or(self.timescale),
            duration: child.duration.or(self.duration),
            start_number: child.start_number.or(self.start_number),
            end_number: child.end_number.or(self.end_number),
            media: child.media.or(self.media),
            initialization: child.initialization.or(self.initialization),
            presentation_time_offset: child
                .presentation_time_offset
                .or(self.presentation_time_offset),
        }
    }
}

fn parse_template(scope: &str) -> Option<SegmentTemplate> {
    let element = elements(scope, "SegmentTemplate").into_iter().next()?;
    let attrs = element.attrs;
    Some(SegmentTemplate {
        timescale: attrs.get("timescale").and_then(|value| value.parse().ok()),
        duration: attrs.get("duration").and_then(|value| value.parse().ok()),
        start_number: attrs
            .get("startNumber")
            .and_then(|value| value.parse().ok()),
        end_number: attrs.get("endNumber").and_then(|value| value.parse().ok()),
        media: attrs.get("media").cloned(),
        initialization: attrs.get("initialization").cloned(),
        presentation_time_offset: attrs
            .get("presentationTimeOffset")
            .and_then(|value| value.parse().ok()),
    })
}

fn expand_template(
    template: &str,
    representation_id: &str,
    bandwidth: Option<u64>,
    number: Option<u64>,
    time: Option<u64>,
) -> String {
    let mut out = String::new();
    let mut last = 0;
    for captures in TEMPLATE_VARIABLE.captures_iter(template) {
        let matched = captures.get(0).expect("whole match");
        out.push_str(&template[last..matched.start()]);
        let value = match &captures[1] {
            "RepresentationID" => representation_id.to_string(),
            "Number" => number.unwrap_or(0).to_string(),
            "Bandwidth" => bandwidth.unwrap_or(0).to_string(),
            "Time" => time.unwrap_or(0).to_string(),
            _ => String::new(),
        };
        let width = captures
            .get(2)
            .and_then(|w| w.as_str().parse::<usize>().ok());
        match width {
            Some(width) => out.push_str(&format!("{value:0>width$}")),
            None => out.push_str(&value),
        }
        last = matched.end();
    }
    out.push_str(&template[last..]);
    out.replace("$$", "$")
}

#[allow(clippy::too_many_arguments)]
fn build_template_segments(
    template: &SegmentTemplate,
    representation_id: &str,
    bandwidth: Option<u64>,
    base: &str,
    period_duration: Option<f64>,
) -> Result<(Option<Segment>, Vec<Segment>), Error> {
    let media = template.media.as_deref().ok_or_else(|| {
        Error::Manifest("DASH SegmentTemplate is missing the media attribute".into())
    })?;
    let timescale = template.timescale.unwrap_or(1).max(1);
    let start_number = template.start_number.unwrap_or(1);
    let presentation_time_offset = template.presentation_time_offset.unwrap_or(0);
    let uses_time = media.contains("$Time");

    let segment_duration = template.duration;
    let count = if let Some(end) = template.end_number {
        end.saturating_sub(start_number) + 1
    } else {
        let Some(duration) = segment_duration else {
            return Err(Error::Manifest(
                "DASH SegmentTemplate without @duration is unsupported (SegmentTimeline is out of scope)"
                    .into(),
            ));
        };
        let Some(period_duration) = period_duration else {
            return Err(Error::Manifest(
                "DASH SegmentTemplate needs a period duration to enumerate segments".into(),
            ));
        };
        let ticks = (period_duration * timescale as f64).ceil().max(0.0) as u64;
        if duration == 0 {
            return Err(Error::Manifest(
                "DASH SegmentTemplate has @duration=0".into(),
            ));
        }
        ticks.div_ceil(duration)
    };

    if uses_time && segment_duration.is_none() {
        return Err(Error::Manifest(
            "DASH $Time$ templates require @duration".into(),
        ));
    }

    let mut segments = Vec::new();
    for index in 0..count {
        let number = start_number + index;
        let time = presentation_time_offset + index * segment_duration.unwrap_or(0);
        let uri = expand_template(
            media,
            representation_id,
            bandwidth,
            Some(number),
            Some(time),
        );
        segments.push(Segment {
            url: resolve_url(base, &uri),
            byte_range: None,
            duration: segment_duration.map(|duration| duration as f64 / timescale as f64),
            sequence: number,
            kind: SegmentKind::Media,
        });
    }

    let init = template.initialization.as_deref().map(|initialization| {
        let uri = expand_template(
            initialization,
            representation_id,
            bandwidth,
            Some(start_number),
            Some(presentation_time_offset),
        );
        Segment {
            url: resolve_url(base, &uri),
            byte_range: None,
            duration: None,
            sequence: 0,
            kind: SegmentKind::Init,
        }
    });

    Ok((init, segments))
}

fn build_list_segments(
    scope: &str,
    base: &str,
    inherited_init: Option<Segment>,
) -> Option<(Option<Segment>, Vec<Segment>)> {
    let list = elements(scope, "SegmentList").into_iter().next()?;
    let body = list.body.unwrap_or_default();
    let timescale = list
        .attrs
        .get("timescale")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1)
        .max(1);
    let segment_duration = list
        .attrs
        .get("duration")
        .and_then(|value| value.parse::<u64>().ok())
        .map(|duration| duration as f64 / timescale as f64);
    let init = initialization(&body, base).or(inherited_init);

    let mut segments = Vec::new();
    for (index, segment) in elements(&body, "SegmentURL").into_iter().enumerate() {
        let Some(media) = segment.attrs.get("media") else {
            continue;
        };
        let byte_range = segment
            .attrs
            .get("mediaRange")
            .and_then(|range| parse_dash_range(range));
        segments.push(Segment {
            url: resolve_url(base, media),
            byte_range,
            duration: segment_duration,
            sequence: index as u64,
            kind: SegmentKind::Media,
        });
    }
    Some((init, segments))
}

fn build_base_segment(scope: &str, base: &str) -> Option<(Option<Segment>, Vec<Segment>)> {
    let segment_base = elements(scope, "SegmentBase").into_iter().next()?;
    let init = initialization(&segment_base.body.unwrap_or_default(), base);
    Some((
        init,
        vec![Segment {
            url: base.to_string(),
            byte_range: None,
            duration: None,
            sequence: 0,
            kind: SegmentKind::Media,
        }],
    ))
}

fn build_segments(
    template: Option<&SegmentTemplate>,
    scope: &str,
    base: &str,
    representation_id: &str,
    bandwidth: Option<u64>,
    period_duration: Option<f64>,
) -> Result<(Option<Segment>, Vec<Segment>), Error> {
    if let Some(template) = template {
        return build_template_segments(
            template,
            representation_id,
            bandwidth,
            base,
            period_duration,
        );
    }

    if let Some((init, segments)) = build_list_segments(scope, base, None) {
        if segments.is_empty() {
            return Err(Error::Manifest(
                "DASH SegmentList has no SegmentURL entries".into(),
            ));
        }
        return Ok((init, segments));
    }

    if let Some((init, segments)) = build_base_segment(scope, base) {
        return Ok((init, segments));
    }

    if base.trim().is_empty() {
        return Err(Error::Manifest(
            "DASH representation has no BaseURL or segment information".into(),
        ));
    }

    // Plain `<BaseURL>` representation: the whole file is one segment.
    Ok((
        None,
        vec![Segment {
            url: base.to_string(),
            byte_range: None,
            duration: None,
            sequence: 0,
            kind: SegmentKind::Media,
        }],
    ))
}

/// Parse a DASH MPD into periods, adaptation sets and representations.
pub fn parse_mpd(text: &str, base_url: &str) -> Result<DashManifest, Error> {
    if text.contains("<ContentProtection") {
        return Err(Error::Manifest(
            "DASH DRM (ContentProtection) is not supported; protected streams are out of scope"
                .into(),
        ));
    }

    let mpd_attrs = elements(text, "MPD")
        .into_iter()
        .next()
        .map(|element| element.attrs)
        .unwrap_or_default();
    if mpd_attrs
        .get("type")
        .map(|kind| kind.eq_ignore_ascii_case("dynamic"))
        .unwrap_or(false)
    {
        return Err(Error::Manifest(
            "live/dynamic DASH manifests are not supported".into(),
        ));
    }

    let duration = mpd_attrs
        .get("mediaPresentationDuration")
        .and_then(|value| parse_iso8601_duration(value));
    let mpd_base = match base_url_in(scope_head(text, "Period")) {
        Some(base) => resolve_url(base_url, &base),
        None => base_url.to_string(),
    };

    let mut periods = Vec::new();
    for period_element in elements(text, "Period") {
        let body = period_element.body.clone().unwrap_or_default();
        let start = period_element
            .attrs
            .get("start")
            .and_then(|value| parse_iso8601_duration(value))
            .unwrap_or(0.0);
        let period_duration = period_element
            .attrs
            .get("duration")
            .and_then(|value| parse_iso8601_duration(value))
            .or_else(|| duration.map(|duration| (duration - start).max(0.0)));

        let period_base = match base_url_in(scope_head(&body, "AdaptationSet")) {
            Some(base) => resolve_url(&mpd_base, &base),
            None => mpd_base.clone(),
        };

        let mut adaptation_sets = Vec::new();
        for set_element in elements(&body, "AdaptationSet") {
            let set_body = set_element.body.clone().unwrap_or_default();
            let set_head = scope_head(&set_body, "Representation");
            let set_base = match base_url_in(set_head) {
                Some(base) => resolve_url(&period_base, &base),
                None => period_base.clone(),
            };
            let set_template = parse_template(set_head);

            let mut kind = match set_element.attrs.get("contentType") {
                Some(value) if value.eq_ignore_ascii_case("audio") => Some(MediaKind::Audio),
                Some(value) if value.eq_ignore_ascii_case("video") => Some(MediaKind::Video),
                _ => set_element
                    .attrs
                    .get("mimeType")
                    .and_then(|mime| kind_from_mime(mime)),
            };
            let mut mime_type = set_element.attrs.get("mimeType").cloned();
            let mut representations = Vec::new();

            for representation_element in elements(&set_body, "Representation") {
                let rep_body = representation_element.body.clone().unwrap_or_default();
                let attrs = representation_element.attrs;
                let base = match base_url_in(&rep_body) {
                    Some(base) => resolve_url(&set_base, &base),
                    None => set_base.clone(),
                };
                let rep_mime = attrs.get("mimeType").cloned();
                if mime_type.is_none() {
                    mime_type = rep_mime.clone();
                }
                if kind.is_none() {
                    if let Some(mime) = rep_mime.as_deref() {
                        kind = kind_from_mime(mime);
                    }
                }

                let representation_id = attrs.get("id").cloned().unwrap_or_default();
                let bandwidth = attrs.get("bandwidth").and_then(|value| value.parse().ok());
                let template = match (set_template.clone(), parse_template(&rep_body)) {
                    (Some(parent), Some(child)) => Some(parent.overlay(child)),
                    (parent, child) => child.or(parent),
                };
                let (mut init, segments) = build_segments(
                    template.as_ref(),
                    &rep_body,
                    &base,
                    &representation_id,
                    bandwidth,
                    period_duration,
                )?;

                // A `SegmentList`/`SegmentBase` initialization may live at the
                // representation level rather than inside the list.
                if init.is_none() {
                    init = initialization(&rep_body, &base);
                }

                representations.push(DashRepresentation {
                    id: representation_id,
                    bandwidth,
                    width: attrs.get("width").and_then(|value| value.parse().ok()),
                    height: attrs.get("height").and_then(|value| value.parse().ok()),
                    codecs: attrs.get("codecs").cloned(),
                    mime_type: rep_mime,
                    init,
                    segments,
                });
            }

            let kind = kind.unwrap_or_else(|| {
                if representations.iter().any(|representation| {
                    representation
                        .mime_type
                        .as_deref()
                        .map_or(false, |mime| mime.starts_with("audio/"))
                }) {
                    MediaKind::Audio
                } else {
                    MediaKind::Video
                }
            });
            adaptation_sets.push(DashAdaptationSet {
                kind,
                mime_type,
                representations,
            });
        }

        periods.push(DashPeriod {
            start,
            duration: period_duration,
            adaptation_sets,
        });
    }

    if periods.is_empty() {
        return Err(Error::Manifest("DASH MPD has no Period".into()));
    }
    if periods
        .iter()
        .all(|period| period.adaptation_sets.is_empty())
    {
        return Err(Error::Manifest("DASH MPD has no AdaptationSet".into()));
    }

    Ok(DashManifest { duration, periods })
}

fn kind_from_mime(mime: &str) -> Option<MediaKind> {
    let mime = mime.trim().to_ascii_lowercase();
    if mime.starts_with("audio/") {
        Some(MediaKind::Audio)
    } else if mime.starts_with("video/") {
        Some(MediaKind::Video)
    } else {
        None
    }
}

/// Split a manifest body into init and media fragments, dropping empty lists.
pub fn fragments(init: Option<Segment>, segments: Vec<Segment>) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segments.len() + usize::from(init.is_some()));
    if let Some(init) = init {
        out.push(init);
    }
    out.extend(segments);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U
#EXT-X-VERSION:3
#EXT-X-STREAM-INF:BANDWIDTH=800000,AVERAGE-BANDWIDTH=700000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\",FRAME-RATE=30
low/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"
high/index.m3u8
";

    const MEDIA: &str = "#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:4
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:4.0,
seg1.ts
#EXT-X-BYTERANGE:500@1000
#EXTINF:4.0,
all.ts
#EXTINF:4.0,
seg3.ts
";

    #[test]
    fn master_parses_attributes_and_resolves_uris() {
        let variants = parse_master(MASTER, "https://cdn.test/path/master.m3u8").expect("master");
        assert_eq!(variants.len(), 2);
        let low = &variants[0];
        assert_eq!(low.uri, "https://cdn.test/path/low/index.m3u8");
        assert_eq!(low.bandwidth, Some(800_000));
        assert_eq!(low.average_bandwidth, Some(700_000));
        assert_eq!(low.height, Some(360));
        assert_eq!(low.codecs.as_deref(), Some("avc1.4d401e,mp4a.40.2"));
        assert_eq!(low.frame_rate, Some(30.0));
        assert_eq!(low.effective_bandwidth(), 700_000);

        let best = best_variant(&variants).expect("best");
        assert_eq!(best.uri, "https://cdn.test/path/high/index.m3u8");
        assert_eq!(best.height, Some(1080));
    }

    #[test]
    fn variant_selection_uses_predicate() {
        let variants = parse_master(MASTER, "https://cdn.test/master.m3u8").expect("master");
        let low = select_variant(&variants, |variant| variant.height == Some(360)).expect("low");
        assert_eq!(low.bandwidth, Some(800_000));
        assert!(select_variant(&variants, |variant| variant.height == Some(144)).is_none());
    }

    #[test]
    fn media_parses_inf_map_and_byte_ranges() {
        let playlist =
            parse_media(MEDIA, "https://cdn.test/path/media.m3u8").expect("media playlist");
        assert_eq!(playlist.segments.len(), 4, "init + 3 segments");
        assert_eq!(playlist.segments[0].kind, SegmentKind::Init);
        assert_eq!(playlist.segments[0].url, "https://cdn.test/path/init.mp4");
        assert_eq!(playlist.segments[1].sequence, 10);
        assert_eq!(playlist.segments[1].duration, Some(4.0));
        assert_eq!(
            playlist.segments[2].byte_range,
            Some(ByteRange {
                offset: 1000,
                length: Some(500)
            })
        );
        assert_eq!(playlist.segments[3].sequence, 12);
        assert_eq!(playlist.total_duration(), 12.0);
        assert_eq!(playlist.target_duration, Some(4.0));
    }

    #[test]
    fn byterange_without_offset_continues_previous_subrange() {
        let text = "#EXTM3U
#EXT-X-BYTERANGE:100@0
seg.ts
#EXT-X-BYTERANGE:100
seg.ts
";
        let playlist = parse_media(text, "https://cdn.test/v/media.m3u8").expect("media");
        assert_eq!(playlist.segments[0].byte_range.expect("first").offset, 0);
        assert_eq!(playlist.segments[1].byte_range.expect("second").offset, 100);
    }

    #[test]
    fn aes128_key_is_rejected_with_a_clear_error() {
        let text = "#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00
#EXTINF:4.0,
seg.ts
";
        let error = parse_media(text, "https://cdn.test/media.m3u8").expect_err("must reject");
        let message = error.to_string();
        assert!(message.contains("AES-128"), "got: {message}");
    }

    #[test]
    fn ext_x_key_method_none_is_allowed() {
        let text = "#EXTM3U
#EXT-X-KEY:METHOD=NONE
#EXTINF:4.0,
seg.ts
";
        assert!(parse_media(text, "https://cdn.test/media.m3u8").is_ok());
    }

    #[test]
    fn low_latency_parts_are_rejected() {
        let text = "#EXTM3U
#EXT-X-PART:DURATION=0.5,URI=\"part0.ts\"
#EXT-X-PART:DURATION=0.5,URI=\"part1.ts\"
";
        let error = parse_media(text, "https://cdn.test/ll.m3u8").expect_err("must reject");
        assert!(error.to_string().contains("low-latency"));
    }

    const MPD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT0H0M12.000S">
  <Period start="PT0S">
    <AdaptationSet contentType="video" mimeType="video/mp4" segmentAlignment="true">
      <SegmentTemplate timescale="1000" duration="4000" startNumber="1"
        initialization="$RepresentationID$/init.mp4"
        media="$RepresentationID$/seg-$Number%05d$-b$Bandwidth$.m4s"/>
      <Representation id="v720" bandwidth="2400000" width="1280" height="720" codecs="avc1.64001f"/>
      <Representation id="v360" bandwidth="800000" width="640" height="360" codecs="avc1.4d401e"/>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4">
      <SegmentTemplate timescale="1000" duration="4000" startNumber="1"
        initialization="audio/init.mp4"
        media="audio/seg-$Time$.m4s"/>
      <Representation id="a128" bandwidth="128000" codecs="mp4a.40.2"/>
    </AdaptationSet>
  </Period>
</MPD>
"#;

    #[test]
    fn mpd_expands_segment_templates() {
        let manifest = parse_mpd(MPD, "https://cdn.test/dash/manifest.mpd").expect("dash manifest");
        assert_eq!(manifest.duration, Some(12.0));
        assert_eq!(manifest.periods.len(), 1);

        let video = manifest.best(MediaKind::Video).expect("video");
        assert_eq!(video.id, "v720");
        assert_eq!(video.segments.len(), 3, "12s / 4s segments");
        assert_eq!(
            video.segments[0].url,
            "https://cdn.test/dash/v720/seg-00001-b2400000.m4s"
        );
        assert_eq!(
            video.segments[2].url,
            "https://cdn.test/dash/v720/seg-00003-b2400000.m4s"
        );
        assert_eq!(video.segments[0].duration, Some(4.0));
        assert_eq!(
            video.init.as_ref().expect("init").url,
            "https://cdn.test/dash/v720/init.mp4"
        );

        let audio = manifest.best(MediaKind::Audio).expect("audio");
        assert_eq!(audio.id, "a128");
        assert_eq!(audio.segments.len(), 3);
        assert_eq!(
            audio.segments[1].url,
            "https://cdn.test/dash/audio/seg-4000.m4s"
        );

        let small = manifest
            .best_matching(MediaKind::Video, |representation| {
                representation.height == Some(360)
            })
            .expect("v360");
        assert_eq!(small.bandwidth, Some(800_000));
    }

    #[test]
    fn mpd_segment_list_and_segment_base() {
        let list = r#"<MPD mediaPresentationDuration="PT8S"><Period>
<AdaptationSet mimeType="video/mp4">
  <Representation id="r1" bandwidth="500000">
    <BaseURL>video.mp4</BaseURL>
    <SegmentList timescale="1000" duration="4000">
      <Initialization sourceURL="init.mp4"/>
      <SegmentURL media="video.mp4" mediaRange="0-999"/>
      <SegmentURL media="video.mp4" mediaRange="1000-1999"/>
    </SegmentList>
  </Representation>
</AdaptationSet></Period></MPD>"#;
        let manifest = parse_mpd(list, "https://cdn.test/v/manifest.mpd").expect("list");
        let video = manifest.best(MediaKind::Video).expect("video");
        assert_eq!(video.segments.len(), 2);
        assert_eq!(
            video.segments[1].byte_range,
            Some(ByteRange {
                offset: 1000,
                length: Some(1000)
            })
        );
        assert_eq!(
            video.init.as_ref().expect("init").url,
            "https://cdn.test/v/init.mp4"
        );

        let base = r#"<MPD mediaPresentationDuration="PT10S"><Period>
<AdaptationSet mimeType="video/mp4">
  <Representation id="r1" bandwidth="800000">
    <BaseURL>main.mp4</BaseURL>
    <SegmentBase indexRange="0-999"><Initialization range="0-99"/></SegmentBase>
  </Representation>
</AdaptationSet></Period></MPD>"#;
        let manifest = parse_mpd(base, "https://cdn.test/v/manifest.mpd").expect("base");
        let video = manifest.best(MediaKind::Video).expect("video");
        assert_eq!(video.segments.len(), 1);
        assert_eq!(video.segments[0].url, "https://cdn.test/v/main.mp4");
        assert_eq!(
            video.init.as_ref().expect("init").byte_range,
            Some(ByteRange {
                offset: 0,
                length: Some(100)
            })
        );
    }

    #[test]
    fn mpd_rejects_drm() {
        let drm = r#"<MPD><Period><AdaptationSet>
<ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"/>
</AdaptationSet></Period></MPD>"#;
        let error = parse_mpd(drm, "https://cdn.test/manifest.mpd").expect_err("must reject");
        assert!(error.to_string().contains("DRM"));
    }

    #[test]
    fn iso8601_durations() {
        assert_eq!(parse_iso8601_duration("PT0H0M12.000S"), Some(12.0));
        assert_eq!(parse_iso8601_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_iso8601_duration("P1DT2S"), Some(86_402.0));
        assert_eq!(parse_iso8601_duration("bogus"), None);
    }

    #[test]
    fn template_flags_and_escaping() {
        let expanded = expand_template(
            "ch-$RepresentationID$/t$Number%03d$-$Time$-$Bandwidth$$$",
            "v1",
            Some(900_000),
            Some(7),
            Some(12_000),
        );
        assert_eq!(expanded, "ch-v1/t007-12000-900000$");
    }
}
