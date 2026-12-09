//! Media model. Field names follow yt-dlp's info-dict conventions so that
//! consumers of `-J` output can be reused.

use serde::{Deserialize, Serialize};

fn is_none_str(v: &Option<String>) -> bool {
    v.is_none()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Format {
    pub format_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_ext")]
    pub ext: String,
    #[serde(default)]
    pub protocol: String,
    /// `None` = unknown, `"none"` = stream has no video.
    #[serde(default, skip_serializing_if = "is_none_str")]
    pub vcodec: Option<String>,
    #[serde(default, skip_serializing_if = "is_none_str")]
    pub acodec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tbr: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vbr: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abr: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesize_approx: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

fn default_ext() -> String {
    "mp4".to_string()
}

impl Default for Format {
    fn default() -> Self {
        Self {
            format_id: "0".into(),
            url: String::new(),
            ext: default_ext(),
            protocol: "https".into(),
            vcodec: None,
            acodec: None,
            width: None,
            height: None,
            fps: None,
            tbr: None,
            vbr: None,
            abr: None,
            asr: None,
            filesize: None,
            filesize_approx: None,
            format_note: None,
            language: None,
        }
    }
}

impl Format {
    pub fn has_video(&self) -> bool {
        self.vcodec.as_deref() != Some("none")
    }

    pub fn has_audio(&self) -> bool {
        self.acodec.as_deref() != Some("none")
    }

    pub fn is_audio_only(&self) -> bool {
        self.has_audio() && !self.has_video()
    }

    pub fn is_video_only(&self) -> bool {
        self.has_video() && !self.has_audio()
    }

    pub fn bytes(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }

    /// Compact codec description for tables: `audio`, `vp9 (video)`,
    /// `avc1 / mp4a`, or `video + audio` when the site exposes no codec info.
    pub fn codecs_label(&self) -> String {
        let video_absent = self.vcodec.as_deref() == Some("none");
        let audio_absent = self.acodec.as_deref() == Some("none");
        if video_absent && !audio_absent {
            return "audio".to_string();
        }
        if !video_absent && audio_absent {
            return match &self.vcodec {
                Some(codec) if codec != "unknown" => format!("{codec} (video)"),
                _ => "video".to_string(),
            };
        }
        match (&self.vcodec, &self.acodec) {
            (Some(v), Some(a)) if v != "none" && a != "none" => format!("{v} / {a}"),
            _ => "video + audio".to_string(),
        }
    }

    pub fn resolution(&self) -> Option<String> {
        match (self.width, self.height) {
            (Some(w), Some(h)) => Some(format!("{w}x{h}")),
            (None, Some(h)) => Some(format!("{h}p")),
            _ => None,
        }
    }

    /// Compact, human-scannable one-line description, e.g. `1080p60 mp4 ~42.1 MiB`.
    pub fn summary(&self) -> String {
        let mut bits: Vec<String> = Vec::new();
        if let Some(res) = self.resolution() {
            let mut res = res;
            if !res.contains('x') {
                if let Some(fps) = self.fps {
                    if fps >= 1.0 {
                        res.push_str(&format!("{fps:.0}"));
                    }
                }
            }
            bits.push(res);
        }
        if self.is_audio_only() {
            let codec = self.acodec.clone().unwrap_or_else(|| "audio".into());
            match self.abr {
                Some(abr) => bits.push(format!("{codec} {abr:.0}k")),
                None => bits.push(codec),
            }
        } else if let Some(v) = &self.vcodec {
            if v != "none" && v != "unknown" {
                bits.push(v.clone());
            }
        }
        bits.push(self.ext.clone());
        if let Some(size) = self.bytes() {
            bits.push(human_bytes(size));
        }
        bits.join(" · ")
    }
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    #[serde(rename = "_type")]
    pub kind: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    pub webpage_url: String,
    pub extractor: String,
    pub extractor_key: String,
    #[serde(default)]
    pub formats: Vec<Format>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
}

impl Info {
    pub fn new(extractor_key: &str, webpage_url: &str) -> Self {
        Self {
            kind: "video".into(),
            id: stable_id(webpage_url),
            title: "Untitled".into(),
            description: None,
            uploader: None,
            duration: None,
            thumbnail: None,
            webpage_url: webpage_url.to_string(),
            extractor: format!("{extractor_key} (ytdlp-rs)"),
            extractor_key: extractor_key.to_string(),
            formats: Vec::new(),
            ext: None,
        }
    }

    pub fn best_thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }

    pub fn duration_label(&self) -> Option<String> {
        let secs = self.duration? as u64;
        Some(format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        ))
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Deterministic short id derived from the URL (FNV-1a), used when a site
/// exposes no id of its own.
pub fn stable_id(url: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in url.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_bytes_units() {
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1024 * 1024 * 3 / 2), "1.5 MiB");
    }

    #[test]
    fn stream_presence() {
        let audio: Format = Format {
            vcodec: Some("none".into()),
            acodec: Some("opus".into()),
            ..Default::default()
        };
        assert!(!audio.has_video());
        assert!(audio.is_audio_only());

        let unknown = Format::default();
        assert!(unknown.has_video());
        assert!(unknown.has_audio());
    }
}
