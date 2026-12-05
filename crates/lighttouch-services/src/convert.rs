//! The engine library's media conversion (`qemu_ios_media_*`, contrib/ios-app/qemu-ios-media.h in qemu-ios): FFmpeg
//! and libx264 live there for the guest's own media, so the import reuses them rather than shipping a second copy.
//! Only a short-lived helper process loads the library for this (the desktop's `lighttouch media-prepare`, Android's
//! `lt_appservice media-prepare`): a running device's process never parses untrusted files, and the engine is
//! never started here.
use crate::{Error, Result};
use serde_json::Value;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

type Api = unsafe extern "C" fn() -> c_int;
type Probe = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_char;
type ProgressFn = unsafe extern "C" fn(*mut c_void, i64, i64) -> c_int;
type Convert = unsafe extern "C" fn(*const c_char, ProgressFn, *mut c_void) -> *mut c_char;
type Free = unsafe extern "C" fn(*mut c_char);

/// The engine library, opened for conversion only.
pub struct Converter {
    probe: Probe,
    convert: Convert,
    free: Free,
}

/// What the probe found in a file (the API's JSON, read).
#[derive(Debug, Clone, Default)]
pub struct Probed {
    pub format: String,
    pub duration_ms: u64,
    pub audio: Option<AudioInfo>,
    pub video: Option<VideoInfo>,
    pub cover: bool,
    pub tags: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct AudioInfo {
    pub codec: String,
    pub profile: Option<String>,
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, Default)]
pub struct VideoInfo {
    pub codec: String,
    pub profile: Option<String>,
    pub level: Option<i64>,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub pix_fmt: String,
    pub rotation: i64,
    pub b_frames: i64,
}

struct Progress<'a> {
    report: &'a mut dyn FnMut(u64, u64) -> bool,
}

unsafe extern "C" fn progress_trampoline(opaque: *mut c_void, done: i64, total: i64) -> c_int {
    // SAFETY: `opaque` is the `Progress` `convert` passed, alive for the call.
    let progress = unsafe { &mut *(opaque as *mut Progress) };
    if (progress.report)(done.max(0) as u64, total.max(0) as u64) { 0 } else { 1 }
}

impl Converter {
    pub fn open(engine: &Path) -> Result<Self> {
        // SAFETY: the engine library's initializers only register QEMU's types; nothing starts until its entry
        // point is called, which this never does.
        let library = unsafe { load(engine) }
            .map_err(|e| Error(format!("This build can't convert media (its engine didn't load: {e}).")))?;
        // Never unloaded: the library's initializers start QEMU's RCU thread, which would run on in unmapped code
        // (the core loads the engine RTLD_NODELETE for the same reason).
        let library: &'static libloading::Library = Box::leak(Box::new(library));
        // SAFETY: the symbols have the types qemu-ios-media.h declares.
        unsafe {
            let missing = |_| Error("This build's engine can't convert media; update LightTouch.".into());
            let api: libloading::Symbol<Api> = library.get(b"qemu_ios_media_api\0").map_err(missing)?;
            if api() < 1 {
                return Err(Error("This build can't convert media.".into()));
            }
            let probe = *library.get::<Probe>(b"qemu_ios_media_probe\0").map_err(missing)?;
            let convert = *library.get::<Convert>(b"qemu_ios_media_convert\0").map_err(missing)?;
            let free = *library.get::<Free>(b"qemu_ios_media_free\0").map_err(missing)?;
            Ok(Self { probe, convert, free })
        }
    }

    fn take(&self, raw: *mut c_char) -> Result<Value> {
        if raw.is_null() {
            return Err(Error("The converter gave no answer.".into()));
        }
        // SAFETY: a NUL-terminated string the library allocated; freed with its own free below.
        let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        unsafe { (self.free)(raw) };
        let value: Value =
            serde_json::from_str(&text).map_err(|_| Error("The converter's answer was unreadable.".into()))?;
        if value["ok"].as_bool() == Some(true) {
            Ok(value)
        } else {
            Err(Error(value["error"].as_str().unwrap_or("The file couldn't be converted.").to_string()))
        }
    }

    /// Streams, tags and length of `path`; its cover, when it has one, written to `cover`.
    pub fn probe(&self, path: &Path, cover: Option<&Path>) -> Result<Probed> {
        let path_c = c_path(path)?;
        let cover_c = cover.map(c_path).transpose()?;
        // SAFETY: valid C strings for the call's duration.
        let raw = unsafe { (self.probe)(path_c.as_ptr(), cover_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())) };
        let v = self.take(raw)?;
        let text = |v: &Value| v.as_str().map(str::to_string);
        let audio = v["audio"].as_object().map(|a| AudioInfo {
            codec: a.get("codec").and_then(Value::as_str).unwrap_or_default().to_string(),
            profile: a.get("profile").and_then(text),
            sample_rate: a.get("sample_rate").and_then(Value::as_u64).unwrap_or(0) as u32,
            channels: a.get("channels").and_then(Value::as_u64).unwrap_or(0) as u32,
        });
        let video = v["video"].as_object().map(|a| VideoInfo {
            codec: a.get("codec").and_then(Value::as_str).unwrap_or_default().to_string(),
            profile: a.get("profile").and_then(text),
            level: a.get("level").and_then(Value::as_i64),
            width: a.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
            height: a.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
            fps: a.get("fps").and_then(Value::as_f64).unwrap_or(0.0),
            pix_fmt: a.get("pix_fmt").and_then(Value::as_str).unwrap_or_default().to_string(),
            rotation: a.get("rotation").and_then(Value::as_i64).unwrap_or(0),
            b_frames: a.get("b_frames").and_then(Value::as_i64).unwrap_or(0),
        });
        let tags = v["tags"]
            .as_object()
            .map(|t| {
                t.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.to_ascii_lowercase(), s.to_string()))).collect()
            })
            .unwrap_or_default();
        Ok(Probed {
            format: v["format"].as_str().unwrap_or_default().to_string(),
            duration_ms: v["duration_ms"].as_u64().unwrap_or(0),
            audio,
            video,
            cover: v["cover"].as_bool().unwrap_or(false),
            tags,
        })
    }

    /// Run one conversion (`request` as qemu-ios-media.h describes it). `progress` gets the output position and the
    /// input's length in ms, and returns false to cancel. The result's JSON on success.
    pub fn convert(&self, request: &Value, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Value> {
        let request = CString::new(request.to_string()).map_err(|_| Error("invalid conversion request".into()))?;
        let mut state = Progress { report: progress };
        // SAFETY: the request string and the progress state outlive the call; the trampoline matches the typedef.
        let raw = unsafe {
            (self.convert)(request.as_ptr(), progress_trampoline, &mut state as *mut Progress as *mut c_void)
        };
        self.take(raw)
    }
}

/// Windows: the engine's own DLLs (FFmpeg's among them) are found beside it, as the core loads it
/// (Portable/src/Os.hpp, LOAD_WITH_ALTERED_SEARCH_PATH); the default search looks beside the executable instead.
#[cfg(windows)]
unsafe fn load(engine: &Path) -> std::result::Result<libloading::Library, libloading::Error> {
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    // SAFETY: as Library::new; only the search order differs.
    unsafe { libloading::os::windows::Library::load_with_flags(engine, LOAD_WITH_ALTERED_SEARCH_PATH) }.map(Into::into)
}

#[cfg(not(windows))]
unsafe fn load(engine: &Path) -> std::result::Result<libloading::Library, libloading::Error> {
    // SAFETY: the caller's.
    unsafe { libloading::Library::new(engine) }
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.to_string_lossy().as_bytes()).map_err(|_| Error("The file's name can't be used.".into()))
}
