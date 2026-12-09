//! yt-dlp-compatible format selector engine.
//!
//! Supports the practical core of `-f`:
//! `best`, `worst`, `bv`/`bestvideo`, `ba`/`bestaudio`, the `*` (allow combined)
//! suffix, `all`, `mergeall`, raw format ids, `/` fallbacks, `+` merges, and
//! `[key op value]` filters with `K`/`M`/`G` suffixes.

use crate::model::{Format, Info};

pub const DEFAULT_SELECTOR: &str = "bv*+ba/b";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    StartsWith,
    EndsWith,
    Truthy,
}

#[derive(Debug, Clone)]
pub struct Filter {
    pub key: String,
    pub cmp: Cmp,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Best,
    Worst,
    BestVideo,
    BestAudio,
    All,
    MergeAll,
    Id(String),
}

#[derive(Debug, Clone)]
pub struct Part {
    pub kind: Kind,
    /// `bv*` / `ba*`: allow a combined stream where the strict form would not.
    pub allow_both: bool,
    pub filters: Vec<Filter>,
    pub raw: String,
}

#[derive(Debug, Clone)]
pub struct Selector {
    pub alternatives: Vec<Vec<Part>>,
    pub raw: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SelectError {
    #[error("invalid format selector: {0}")]
    Parse(String),
    #[error("no format matched selector `{0}`")]
    NoMatch(String),
}

/// The resolved outcome of a selector: what will actually be fetched.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub video: Option<Format>,
    pub audio: Option<Format>,
    pub extras: Vec<Format>,
    pub requires_merge: bool,
    pub format_id: String,
    pub selector: String,
}

impl Selection {
    pub fn formats(&self) -> Vec<&Format> {
        let mut out = Vec::new();
        if let Some(v) = &self.video {
            out.push(v);
        }
        if let Some(a) = &self.audio {
            out.push(a);
        }
        for e in &self.extras {
            out.push(e);
        }
        out
    }

    pub fn total_bytes(&self) -> Option<u64> {
        let formats = self.formats();
        if formats.is_empty() || formats.iter().any(|f| f.bytes().is_none()) {
            return None;
        }
        Some(formats.iter().filter_map(|f| f.bytes()).sum())
    }

    pub fn container_ext(&self) -> String {
        self.video
            .as_ref()
            .map(|f| f.ext.clone())
            .or_else(|| self.audio.as_ref().map(|f| f.ext.clone()))
            .unwrap_or_else(|| "mp4".into())
    }

    /// e.g. `137 (1080p) + 251 (opus 160k) → merge` for the UI summary pane.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .formats()
            .iter()
            .map(|f| format!("{} ({})", f.format_id, f.summary()))
            .collect();
        let joined = parts.join(" + ");
        if self.requires_merge {
            format!("{joined}  →  merge")
        } else {
            joined
        }
    }
}

impl Selector {
    pub fn parse(input: &str) -> Result<Self, SelectError> {
        let raw = input.trim();
        if raw.is_empty() {
            return Err(SelectError::Parse("empty selector".into()));
        }
        let mut alternatives = Vec::new();
        for alt in split_top(raw, '/') {
            let alt = alt.trim();
            if alt.is_empty() {
                return Err(SelectError::Parse(format!("empty alternative in `{raw}`")));
            }
            let mut parts = Vec::new();
            for piece in split_top(alt, '+') {
                parts.push(Part::parse(piece.trim())?);
            }
            alternatives.push(parts);
        }
        Ok(Self {
            alternatives,
            raw: raw.to_string(),
        })
    }
}

impl Part {
    fn parse(piece: &str) -> Result<Self, SelectError> {
        if piece.is_empty() {
            return Err(SelectError::Parse("empty format part".into()));
        }
        let (name, filter_src) = match piece.find('[') {
            Some(idx) => (&piece[..idx], &piece[idx..]),
            None => (piece, ""),
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(SelectError::Parse(format!(
                "missing format name in `{piece}`"
            )));
        }
        let allow_both = name.ends_with('*');
        let base = name.trim_end_matches('*').trim().to_ascii_lowercase();
        let kind = match base.as_str() {
            "best" | "b" => Kind::Best,
            "worst" | "w" => Kind::Worst,
            "bestvideo" | "bv" => Kind::BestVideo,
            "bestaudio" | "ba" => Kind::BestAudio,
            "all" => Kind::All,
            "mergeall" => Kind::MergeAll,
            _ => Kind::Id(base),
        };
        let filters = parse_filters(filter_src)?;
        Ok(Self {
            kind,
            allow_both,
            filters,
            raw: piece.to_string(),
        })
    }
}

fn parse_filters(mut src: &str) -> Result<Vec<Filter>, SelectError> {
    let mut out = Vec::new();
    src = src.trim();
    while !src.is_empty() {
        if !src.starts_with('[') {
            return Err(SelectError::Parse(format!("expected `[` in `{src}`")));
        }
        let end = src
            .find(']')
            .ok_or_else(|| SelectError::Parse(format!("unclosed filter in `{src}`")))?;
        let body = &src[1..end];
        out.push(Filter::parse(body)?);
        src = src[end + 1..].trim();
    }
    Ok(out)
}

impl Filter {
    fn parse(src: &str) -> Result<Self, SelectError> {
        const OPS: [(&str, Cmp); 9] = [
            ("<=", Cmp::Le),
            (">=", Cmp::Ge),
            ("!=", Cmp::Ne),
            ("^=", Cmp::StartsWith),
            ("$=", Cmp::EndsWith),
            ("<", Cmp::Lt),
            (">", Cmp::Gt),
            ("=", Cmp::Eq),
            ("~=", Cmp::Eq),
        ];
        let src = src.trim();
        if src.is_empty() {
            return Err(SelectError::Parse("empty filter".into()));
        }
        for (op, cmp) in OPS {
            if let Some(idx) = src.find(op) {
                let key = src[..idx].trim().to_ascii_lowercase();
                let value = src[idx + op.len()..].trim();
                if key.is_empty() || value.is_empty() {
                    return Err(SelectError::Parse(format!("incomplete filter `[{src}]`")));
                }
                return Ok(Self {
                    key,
                    cmp,
                    raw: value.to_string(),
                });
            }
        }
        Ok(Self {
            key: src.to_ascii_lowercase(),
            cmp: Cmp::Truthy,
            raw: String::new(),
        })
    }

    pub fn matches(&self, f: &Format) -> bool {
        if self.cmp == Cmp::Truthy {
            return match self.key.as_str() {
                "hasvid" => f.has_video(),
                "hasaud" => f.has_audio(),
                "hls" => f.protocol.contains("m3u8") || f.protocol.contains("hls"),
                "dash" => f.protocol.contains("mpd") || f.protocol.contains("dash"),
                _ => false,
            };
        }
        if let Some(actual) = number_field(f, &self.key) {
            let Some(want) = parse_number(&self.raw) else {
                return false;
            };
            return compare_num(actual, want, self.cmp);
        }
        match string_field(f, &self.key) {
            Some(actual) => compare_str(&actual, &self.raw, self.cmp),
            None => false,
        }
    }
}

fn number_field(f: &Format, key: &str) -> Option<f64> {
    match key {
        "height" => f.height.map(f64::from),
        "width" => f.width.map(f64::from),
        "fps" => f.fps.map(f64::from),
        "tbr" => f.tbr,
        "vbr" => f.vbr,
        "abr" => f.abr,
        "asr" => f.asr.map(f64::from),
        "filesize" => f.bytes().map(|v| v as f64),
        _ => None,
    }
}

fn string_field(f: &Format, key: &str) -> Option<String> {
    match key {
        "ext" => Some(f.ext.clone()),
        "format_id" | "id" => Some(f.format_id.clone()),
        "protocol" => Some(f.protocol.clone()),
        "vcodec" => Some(f.vcodec.clone().unwrap_or_else(|| "unknown".into())),
        "acodec" => Some(f.acodec.clone().unwrap_or_else(|| "unknown".into())),
        "lang" | "language" => f.language.clone(),
        "format_note" => f.format_note.clone(),
        _ => None,
    }
}

fn parse_number(src: &str) -> Option<f64> {
    let s = src.trim();
    let (body, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1e3),
        'm' | 'M' => (&s[..s.len() - 1], 1e6),
        'g' | 'G' => (&s[..s.len() - 1], 1e9),
        _ => (s, 1.0),
    };
    body.parse::<f64>().ok().map(|v| v * mult)
}

fn compare_num(a: f64, b: f64, cmp: Cmp) -> bool {
    match cmp {
        Cmp::Lt => a < b,
        Cmp::Le => a <= b,
        Cmp::Gt => a > b,
        Cmp::Ge => a >= b,
        Cmp::Eq => (a - b).abs() < f64::EPSILON,
        Cmp::Ne => (a - b).abs() >= f64::EPSILON,
        _ => false,
    }
}

fn compare_str(a: &str, b: &str, cmp: Cmp) -> bool {
    match cmp {
        Cmp::Eq => a.eq_ignore_ascii_case(b),
        Cmp::Ne => !a.eq_ignore_ascii_case(b),
        Cmp::StartsWith => a.to_ascii_lowercase().starts_with(&b.to_ascii_lowercase()),
        Cmp::EndsWith => a.to_ascii_lowercase().ends_with(&b.to_ascii_lowercase()),
        Cmp::Lt => a < b,
        Cmp::Le => a <= b,
        Cmp::Gt => a > b,
        Cmp::Ge => a >= b,
        Cmp::Truthy => false,
    }
}

fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth: i32 = 0;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            _ => {}
        }
        if ch == sep && depth == 0 {
            out.push(&s[start..i]);
            start = i + ch.len_utf8();
        }
    }
    out.push(&s[start..]);
    out
}

fn video_score(f: &Format) -> (i64, i64, i64, i64) {
    let height = f.height.unwrap_or(0) as i64;
    let fps = (f.fps.unwrap_or(0.0) * 10.0) as i64;
    let tbr = (f.tbr.unwrap_or(0.0) * 100.0) as i64;
    let size = f.bytes().unwrap_or(0) as i64;
    (height, fps, tbr, size)
}

fn audio_score(f: &Format) -> (i64, i64, i64) {
    let abr = (f.abr.unwrap_or(0.0) * 100.0) as i64;
    let asr = f.asr.unwrap_or(0) as i64;
    let tbr = (f.tbr.unwrap_or(0.0) * 100.0) as i64;
    (abr, asr, tbr)
}

fn highest(mut pool: Vec<Format>) -> Option<Format> {
    pool.sort_by(|a, b| {
        video_score(b)
            .cmp(&video_score(a))
            .then_with(|| a.format_id.cmp(&b.format_id))
    });
    pool.into_iter().next()
}

fn lowest(mut pool: Vec<Format>) -> Option<Format> {
    pool.sort_by(|a, b| {
        video_score(a)
            .cmp(&video_score(b))
            .then_with(|| a.format_id.cmp(&b.format_id))
    });
    pool.into_iter().next()
}

fn best_audio(mut pool: Vec<Format>) -> Option<Format> {
    pool.sort_by(|a, b| {
        audio_score(b)
            .cmp(&audio_score(a))
            .then_with(|| a.format_id.cmp(&b.format_id))
    });
    pool.into_iter().next()
}

fn pick(info: &Info, part: &Part) -> Vec<Format> {
    let usable: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| !f.url.is_empty() && part.filters.iter().all(|flt| flt.matches(f)))
        .cloned()
        .collect();

    match &part.kind {
        Kind::Id(id) => usable
            .into_iter()
            .filter(|f| f.format_id.eq_ignore_ascii_case(id))
            .collect(),
        Kind::All | Kind::MergeAll => {
            let mut all = usable;
            all.sort_by(|a, b| video_score(b).cmp(&video_score(a)));
            all
        }
        Kind::BestVideo => {
            let mut pool: Vec<Format> = usable.into_iter().filter(|f| f.has_video()).collect();
            if !part.allow_both {
                pool.retain(|f| !f.has_audio());
            }
            highest(pool).into_iter().collect()
        }
        Kind::BestAudio => {
            let mut pool: Vec<Format> = usable.into_iter().filter(|f| f.has_audio()).collect();
            if !part.allow_both {
                pool.retain(|f| !f.has_video());
            }
            best_audio(pool).into_iter().collect()
        }
        Kind::Worst => {
            let pool: Vec<Format> = usable;
            lowest(pool).into_iter().collect()
        }
        Kind::Best => {
            let mut combined: Vec<Format> = usable
                .iter()
                .filter(|f| f.has_video() && f.has_audio())
                .cloned()
                .collect();
            if combined.is_empty() {
                combined = usable.into_iter().filter(|f| f.has_video()).collect();
            }
            highest(combined).into_iter().collect()
        }
    }
}

fn build(picked: Vec<Format>, raw: &str) -> Selection {
    let mut video = None;
    let mut audio = None;
    let mut extras = Vec::new();

    if picked.len() == 1 {
        let f = picked.into_iter().next().expect("len checked");
        if f.has_video() {
            video = Some(f);
        } else {
            audio = Some(f);
        }
    } else {
        for f in picked {
            if f.has_video() && video.is_none() {
                video = Some(f);
            } else if f.has_audio() && !f.has_video() && audio.is_none() {
                audio = Some(f);
            } else {
                extras.push(f);
            }
        }
    }

    // A combined stream already carries audio. Merging a second audio track
    // duplicates it (and ffmpeg may re-encode or drop one), so prefer the
    // single file. This mirrors what accurate codec labels give yt-dlp for free.
    if video.as_ref().map(|v| v.has_audio()).unwrap_or(false) && audio.is_some() {
        audio = None;
        extras.retain(|f| !f.is_audio_only());
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = &video {
        parts.push(v.format_id.clone());
    }
    if let Some(a) = &audio {
        parts.push(a.format_id.clone());
    }
    for e in &extras {
        parts.push(e.format_id.clone());
    }
    let count = video.is_some() as usize + audio.is_some() as usize + extras.len();

    Selection {
        video,
        audio,
        extras,
        requires_merge: count > 1,
        format_id: parts.join("+"),
        selector: raw.to_string(),
    }
}

pub fn resolve(info: &Info, selector: &str) -> Result<Selection, SelectError> {
    let parsed = Selector::parse(selector)?;
    resolve_parsed(info, &parsed)
}

pub fn resolve_parsed(info: &Info, selector: &Selector) -> Result<Selection, SelectError> {
    for alternative in &selector.alternatives {
        let mut picked: Vec<Format> = Vec::new();
        let mut complete = true;
        for part in alternative {
            let mut got = pick(info, part);
            if got.is_empty() {
                complete = false;
                break;
            }
            picked.append(&mut got);
        }
        if complete && !picked.is_empty() {
            return Ok(build(picked, &selector.raw));
        }
    }
    Err(SelectError::NoMatch(selector.raw.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(id: &str, w: u32, h: u32, vcodec: &str, acodec: &str, ext: &str) -> Format {
        Format {
            format_id: id.into(),
            url: format!("https://cdn.example/{id}"),
            ext: ext.into(),
            vcodec: Some(vcodec.into()),
            acodec: Some(acodec.into()),
            width: Some(w),
            height: Some(h),
            fps: Some(30.0),
            tbr: Some(1000.0),
            ..Default::default()
        }
    }

    fn audio(id: &str, abr: f64) -> Format {
        Format {
            format_id: id.into(),
            url: format!("https://cdn.example/{id}"),
            ext: "m4a".into(),
            vcodec: Some("none".into()),
            acodec: Some("aac".into()),
            abr: Some(abr),
            ..Default::default()
        }
    }

    fn library() -> Info {
        let mut info = Info::new("test", "https://example.test/v/1");
        info.formats = vec![
            fmt("137", 1920, 1080, "avc1", "none", "mp4"),
            fmt("136", 1280, 720, "avc1", "none", "mp4"),
            fmt("18", 640, 360, "avc1", "mp4a", "mp4"),
            audio("140", 128.0),
            audio("251", 160.0),
        ];
        info
    }

    fn progressive_only() -> Info {
        let mut info = Info::new("test", "https://example.test/v/2");
        info.formats = vec![fmt("18", 640, 360, "avc1", "mp4a", "mp4")];
        info
    }

    #[test]
    fn best_prefers_combined() {
        let sel = resolve(&library(), "best").unwrap();
        assert_eq!(sel.format_id, "18");
        assert!(!sel.requires_merge);
        assert_eq!(sel.video.unwrap().height, Some(360));
    }

    #[test]
    fn bestvideo_is_strictly_video_only() {
        let sel = resolve(&library(), "bestvideo").unwrap();
        assert_eq!(sel.format_id, "137");
        assert!(sel.audio.is_none());
    }

    #[test]
    fn bestaudio_picks_highest_bitrate() {
        let sel = resolve(&library(), "ba").unwrap();
        assert_eq!(sel.format_id, "251");
        assert!(sel.video.is_none());
    }

    #[test]
    fn default_selector_merges_on_split_streams() {
        let sel = resolve(&library(), DEFAULT_SELECTOR).unwrap();
        assert_eq!(sel.format_id, "137+251");
        assert!(sel.requires_merge);
        assert_eq!(sel.video.as_ref().unwrap().height, Some(1080));
    }

    #[test]
    fn default_selector_falls_back_to_progressive() {
        let sel = resolve(&progressive_only(), DEFAULT_SELECTOR).unwrap();
        assert_eq!(sel.format_id, "18");
        assert!(!sel.requires_merge);
    }

    #[test]
    fn height_filter_and_fallback_chain() {
        let sel = resolve(&library(), "bestvideo[height<=720]+bestaudio/best").unwrap();
        assert_eq!(sel.format_id, "136+251");
        assert!(sel.requires_merge);
    }

    #[test]
    fn ext_filter() {
        let sel = resolve(&library(), "ba[ext=m4a]").unwrap();
        assert_eq!(sel.format_id, "251");
        let err = resolve(&library(), "ba[ext=wav]").unwrap_err();
        assert!(matches!(err, SelectError::NoMatch(_)));
    }

    #[test]
    fn codec_filter_uses_none_convention() {
        let sel = resolve(&library(), "bv[vcodec!=none]").unwrap();
        assert_eq!(sel.format_id, "137");
        assert!(!sel.video.unwrap().has_audio());
    }

    #[test]
    fn explicit_id_chain() {
        let sel = resolve(&library(), "137+140").unwrap();
        assert_eq!(sel.format_id, "137+140");
        assert!(sel.requires_merge);
        assert_eq!(sel.container_ext(), "mp4");
    }

    #[test]
    fn all_returns_everything() {
        let sel = resolve(&library(), "all").unwrap();
        assert_eq!(sel.formats().len(), 5);
        assert!(sel.requires_merge);
    }

    #[test]
    fn invalid_selectors_are_rejected() {
        assert!(Selector::parse("bestvideo[height<=").is_err());
        assert!(Selector::parse("best[]").is_err());
        assert!(Selector::parse("").is_err());
        assert!(Selector::parse("best/").is_err());
        assert!(resolve(&library(), "best[ext=wav]").is_err());
    }

    #[test]
    fn numeric_suffixes() {
        assert_eq!(parse_number("100M"), Some(100.0 * 1e6));
        assert_eq!(parse_number("2k"), Some(2000.0));
        let mut info = library();
        info.formats[0].filesize = Some(50 * 1024 * 1024);
        let sel = resolve(&info, "bv[filesize<100M]").unwrap();
        assert_eq!(sel.format_id, "137");
    }

    #[test]
    fn combined_stream_does_not_take_a_second_audio_track() {
        let mut info = Info::new("test", "https://example.test/page");
        info.formats = vec![
            Format {
                format_id: "0".into(),
                url: "https://cdn.example/a.mp4".into(),
                ext: "mp4".into(),
                ..Default::default()
            },
            Format {
                format_id: "1".into(),
                url: "https://cdn.example/a.ogg".into(),
                ext: "ogg".into(),
                vcodec: Some("none".into()),
                acodec: Some("vorbis".into()),
                ..Default::default()
            },
        ];
        let sel = resolve(&info, DEFAULT_SELECTOR).unwrap();
        assert_eq!(sel.format_id, "0");
        assert!(!sel.requires_merge);
    }

    #[test]
    fn worst_is_lowest() {
        // Audio formats score height 0, so `worst` lands on the first by id.
        let sel = resolve(&library(), "worst").unwrap();
        assert_eq!(sel.format_id, "140");
    }

    #[test]
    fn totals_only_when_known() {
        let sel = resolve(&library(), "137+140").unwrap();
        assert_eq!(sel.total_bytes(), None);
    }
}
