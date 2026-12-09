//! JNI surface for the Android app.
//!
//! The desktop app links `ytdlp-core` directly; Android loads it as
//! `libytdlp_rs.so` and talks to it through the two functions in `android.rs`.
//! Keeping the DTOs here (rather than in Kotlin) means the wire contract is
//! typed and tested on the Rust side.

#[cfg(target_os = "android")]
mod android;

/// Host builds compile an inert library so `cargo test`/`cargo check` on the
/// workspace do not need an Android toolchain.
#[cfg(not(target_os = "android"))]
pub fn host_build_note() -> &'static str {
    "ytdlp-ffi exports JNI symbols only when built for an Android target"
}
