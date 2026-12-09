package dev.ytdlprs

/**
 * Kotlin side of the JNI contract. The Rust crate `ytdlp-ffi` is built into
 * `libytdlp_rs.so` by `scripts/build-android.ps1` (cargo-ndk) and packaged
 * from `app/src/main/jniLibs`.
 */
class NativeEngine private constructor() {
    companion object {
        init {
            System.loadLibrary("ytdlp_rs")
        }

        /** Returns the JSON probe payload described in `crates/ffi/src/android.rs`. */
        @JvmStatic
        external fun probeJson(url: String): String

        /** Returns `{ "ok": bool, "path": string?, "error": string? }`. */
        @JvmStatic
        external fun download(url: String, selector: String, destDir: String): String
    }
}
