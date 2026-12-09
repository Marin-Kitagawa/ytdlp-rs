//! JNI entry points. Kotlin mirrors `ProbeDto` / `DownloadDto` field-for-field.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use serde::Serialize;

use ytdlp_core::{download, resolve, Format, Info, Selection, DEFAULT_SELECTOR};

#[derive(Serialize)]
struct FormatDto {
    id: String,
    ext: String,
    height: Option<u32>,
    fps: Option<f32>,
    codecs: String,
    size: Option<u64>,
    protocol: String,
}

#[derive(Serialize)]
struct SelectionDto {
    format_id: String,
    video_id: Option<String>,
    audio_id: Option<String>,
    requires_merge: bool,
    container: String,
    total_bytes: Option<u64>,
    summary: String,
}

#[derive(Serialize)]
struct ProbeDto {
    title: String,
    id: String,
    extractor: String,
    formats: Vec<FormatDto>,
    selection: Option<SelectionDto>,
    error: Option<String>,
}

#[derive(Serialize)]
struct DownloadDto {
    ok: bool,
    path: Option<String>,
    error: Option<String>,
}

impl ProbeDto {
    fn failure(message: impl Into<String>) -> Self {
        Self {
            title: String::new(),
            id: String::new(),
            extractor: String::new(),
            formats: Vec::new(),
            selection: None,
            error: Some(message.into()),
        }
    }
}

impl DownloadDto {
    fn failure(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            path: None,
            error: Some(message.into()),
        }
    }
}

fn format_dto(format: &Format) -> FormatDto {
    FormatDto {
        id: format.format_id.clone(),
        ext: format.ext.clone(),
        height: format.height,
        fps: format.fps,
        codecs: format.codecs_label(),
        size: format.bytes(),
        protocol: format.protocol.clone(),
    }
}

fn selection_dto(selection: &Selection) -> SelectionDto {
    SelectionDto {
        format_id: selection.format_id.clone(),
        video_id: selection.video.as_ref().map(|f| f.format_id.clone()),
        audio_id: selection.audio.as_ref().map(|f| f.format_id.clone()),
        requires_merge: selection.requires_merge,
        container: if selection.requires_merge {
            download::merge_ext(selection)
        } else {
            selection.container_ext()
        },
        total_bytes: selection.total_bytes(),
        summary: selection.summary(),
    }
}

fn probe_impl(url: &str) -> ProbeDto {
    match ytdlp_core::extract(url) {
        Ok(info) => ProbeDto {
            title: info.title.clone(),
            id: info.id.clone(),
            extractor: info.extractor_key.clone(),
            formats: info.formats.iter().map(format_dto).collect(),
            selection: resolve(&info, DEFAULT_SELECTOR)
                .ok()
                .as_ref()
                .map(selection_dto),
            error: None,
        },
        Err(err) => ProbeDto::failure(err.to_string()),
    }
}

fn download_impl(url: &str, selector: &str, dest_dir: &str) -> DownloadDto {
    let info: Info = match ytdlp_core::extract(url) {
        Ok(info) => info,
        Err(err) => return DownloadDto::failure(err.to_string()),
    };
    let selector = if selector.trim().is_empty() {
        DEFAULT_SELECTOR
    } else {
        selector
    };
    let selection = match resolve(&info, selector) {
        Ok(selection) => selection,
        Err(err) => return DownloadDto::failure(err.to_string()),
    };
    let dir = PathBuf::from(dest_dir);
    match download::download_selection(
        &selection,
        &info,
        &dir,
        download::DEFAULT_TEMPLATE,
        &download::DownloadOptions::default(),
        &mut |_, _, _| {},
    ) {
        Ok(path) => DownloadDto {
            ok: true,
            path: Some(path.display().to_string()),
            error: None,
        },
        Err(err) => DownloadDto::failure(err.to_string()),
    }
}

fn to_jstring(env: &mut JNIEnv<'_>, payload: String) -> jstring {
    match env.new_string(payload) {
        Ok(value) => value.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn read_arg(env: &mut JNIEnv<'_>, value: &JString<'_>, name: &str) -> Result<String, String> {
    env.get_string(value)
        .map(|s| s.into())
        .map_err(|e| format!("invalid `{name}` argument: {e}"))
}

/// `NativeEngine.probeJson(url: String): String`
#[no_mangle]
pub extern "system" fn Java_dev_ytdlprs_NativeEngine_probeJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    url: JString<'local>,
) -> jstring {
    let url = match read_arg(&mut env, &url, "url") {
        Ok(url) => url,
        Err(err) => return to_jstring(&mut env, serde_error(&err)),
    };

    let payload = catch_unwind(AssertUnwindSafe(|| probe_impl(&url)))
        .unwrap_or_else(|_| ProbeDto::failure("native panic while probing URL"));

    let json = serde_json::to_string(&payload)
        .unwrap_or_else(|e| serde_error(&format!("could not serialize probe: {e}")));
    to_jstring(&mut env, json)
}

/// `NativeEngine.download(url: String, selector: String, destDir: String): String`
#[no_mangle]
pub extern "system" fn Java_dev_ytdlprs_NativeEngine_download<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    url: JString<'local>,
    selector: JString<'local>,
    dest_dir: JString<'local>,
) -> jstring {
    let url = match read_arg(&mut env, &url, "url") {
        Ok(value) => value,
        Err(err) => return to_jstring(&mut env, serde_error(&err)),
    };
    let selector = match read_arg(&mut env, &selector, "selector") {
        Ok(value) => value,
        Err(err) => return to_jstring(&mut env, serde_error(&err)),
    };
    let dest_dir = match read_arg(&mut env, &dest_dir, "destDir") {
        Ok(value) => value,
        Err(err) => return to_jstring(&mut env, serde_error(&err)),
    };

    let payload = catch_unwind(AssertUnwindSafe(|| {
        download_impl(&url, &selector, &dest_dir)
    }))
    .unwrap_or_else(|_| DownloadDto::failure("native panic while downloading"));

    let json = serde_json::to_string(&payload)
        .unwrap_or_else(|e| serde_error(&format!("could not serialize download: {e}")));
    to_jstring(&mut env, json)
}

fn serde_error(message: &str) -> String {
    // Hand-rolled to stay dependency-free inside the error path.
    let escaped = message.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{{\"error\":\"{escaped}\"}}")
}
