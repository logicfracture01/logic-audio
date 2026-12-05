//! Neural speech: ONNX Runtime through the C API, plus eSpeak phonemization.
//!
//! ONNX Runtime is loaded with `dlopen`, so the binary runs (with eSpeak) even
//! when a native graph is not installed. Function slots are addressed by their
//! stable index in `OrtApi` (the struct is an array of function pointers).

use crate::config::{espeak_binary, nested_num, nested_str, nested_bool};
use crate::engines::SynthRequest;
use crate::json::{self, Value};
use crate::util::{
    ensure_dir, fail, file_size, random_hex, safe_unlink, Result,
};
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
const KOKORO_LIMIT: usize = 500;
const ORT_API_VERSION: u32 = 32;

// OrtApi slots, verified against onnxruntime_c_api.h (v32).
const FP_GET_ERROR_MESSAGE: usize = 2;
const FP_CREATE_ENV: usize = 3;
const FP_CREATE_SESSION: usize = 7;
const FP_RUN: usize = 9;
const FP_CREATE_SESSION_OPTIONS: usize = 10;
const FP_DISABLE_MEM_PATTERN: usize = 17;
const FP_DISABLE_CPU_MEM_ARENA: usize = 19;
const FP_SET_GRAPH_OPT: usize = 23;
const FP_SET_INTRA_THREADS: usize = 24;
const FP_SET_INTER_THREADS: usize = 25;
const FP_CREATE_TENSOR_WITH_DATA: usize = 49;
const FP_GET_TENSOR_MUTABLE_DATA: usize = 51;
const FP_GET_TENSOR_SHAPE_ELEMENT_COUNT: usize = 64;
const FP_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const FP_SESSION_OUTPUT_NAME: usize = 37;
const FP_GET_ALLOCATOR: usize = 78;
const FP_RELEASE_ENV: usize = 92;
const FP_RELEASE_STATUS: usize = 93;
const FP_RELEASE_MEMORY_INFO: usize = 94;
const FP_RELEASE_SESSION: usize = 95;
const FP_RELEASE_VALUE: usize = 96;
const FP_RELEASE_SESSION_OPTIONS: usize = 100;

const ONNX_FLOAT: i32 = 1;
const ONNX_INT64: i32 = 7;

#[cfg(not(windows))]
extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

#[derive(Clone, Debug)]
pub struct OrtLocation {
    pub root: PathBuf,
    pub lib_dir: PathBuf,
    pub lib: PathBuf,
}

pub struct NativeStatus {
    pub ok: bool,
    pub reason: String,
    pub hint: String,
    pub ort: Option<OrtLocation>,
}

pub fn find_ort(config: &Value) -> Option<OrtLocation> {
    for root in crate::limits::ort_roots(config) {
        let nested = root.join("include").join("onnxruntime").join("onnxruntime_c_api.h");
        let flat = root.join("include").join("onnxruntime_c_api.h");
        if !nested.exists() && !flat.exists() {
            continue;
        }
        let lib_dir = root.join("lib");
        let lib = fs::read_dir(&lib_dir).ok().and_then(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .find(|p| {
                    let n = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                    n.starts_with("libonnxruntime.so")
                        || n.starts_with("libonnxruntime.dylib")
                        || n == "onnxruntime.dll"
                })
        });
        if let Some(lib) = lib {
            return Some(OrtLocation { root, lib_dir, lib });
        }
    }
    None
}

pub fn native_status(config: &Value) -> NativeStatus {
    match find_ort(config) {
        Some(ort) => NativeStatus {
            ok: true,
            reason: String::new(),
            hint: String::new(),
            ort: Some(ort),
        },
        None => NativeStatus {
            ok: false,
            reason: "ONNX Runtime headers and library were not found".into(),
            hint: "pkg install onnxruntime, or set LOGIC_AUDIO_ORT_PREFIX to include/onnxruntime and lib/libonnxruntime.so".into(),
            ort: None,
        },
    }
}

// ── ONNX Runtime dynamic API ───────────────────────────────────────────────

struct OrtApi {
    handle: *mut c_void,
    api: *const c_void,
}

unsafe impl Send for OrtApi {}
unsafe impl Sync for OrtApi {}

impl OrtApi {
    fn open(location: &OrtLocation) -> Result<OrtApi> {
        #[cfg(windows)]
        {
            let _ = location;
            return fail(
                "E_ENGINE",
                "native ONNX loading is not supported on Windows in this build",
                "",
            );
        }
        #[cfg(not(windows))]
        {
            let path = CString::new(location.lib.to_string_lossy().to_string())
                .map_err(|_| crate::util::LogicError::new("E_ENGINE", "invalid ONNX library path", ""))?;
            let handle = unsafe { dlopen(path.as_ptr(), 2) };
            if handle.is_null() {
                let err = unsafe {
                    let e = dlerror();
                    if e.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(e).to_string_lossy().to_string()
                    }
                };
                return fail(
                    "E_ENGINE",
                    format!("cannot load ONNX Runtime library: {}", location.lib.display()),
                    err,
                );
            }
            let sym = CString::new("OrtGetApiBase").unwrap();
            let base = unsafe { dlsym(handle, sym.as_ptr()) };
            if base.is_null() {
                return fail("E_ENGINE", "ONNX Runtime is missing OrtGetApiBase", "");
            }
            // OrtGetApiBase() returns an OrtApiBase whose first field is GetApi.
            let get_base: unsafe extern "C" fn() -> *const c_void =
                unsafe { std::mem::transmute(base) };
            let api_base = unsafe { get_base() };
            if api_base.is_null() {
                return fail("E_ENGINE", "OrtGetApiBase returned null", "");
            }
            // OrtApiBase: GetApi at slot 0, GetVersionString at slot 1.
            let get_api_ptr = unsafe { *(api_base as *const *const c_void) };
            if get_api_ptr.is_null() {
                return fail("E_ENGINE", "ONNX Runtime is missing GetApi", "");
            }
            let get_api: unsafe extern "C" fn(u32) -> *const c_void =
                unsafe { std::mem::transmute(get_api_ptr) };
            let api = unsafe { get_api(ORT_API_VERSION) };
            if api.is_null() {
                return fail(
                    "E_ENGINE",
                    format!(
                        "ONNX Runtime does not support C API version {ORT_API_VERSION}"
                    ),
                    "install a newer onnxruntime, or rebuild logic-audio",
                );
            }
            Ok(OrtApi { handle, api })
        }
    }

    fn slot(&self, index: usize) -> *const c_void {
        unsafe { *(self.api as *const *const c_void).add(index) }
    }

    fn create_env(&self) -> Result<*mut c_void> {
        unsafe {
            let f: unsafe extern "C" fn(i32, *const c_char, *mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(FP_CREATE_ENV));
            let name = CString::new("logic-audio").unwrap();
            let mut env: *mut c_void = std::ptr::null_mut();
            self.check(f(2, name.as_ptr(), &mut env), "CreateEnv")?;
            Ok(env)
        }
    }

    fn create_session_options(&self, threads: i64, low_memory: bool) -> Result<*mut c_void> {
        unsafe {
            let create: unsafe extern "C" fn(*mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(FP_CREATE_SESSION_OPTIONS));
            let mut opts: *mut c_void = std::ptr::null_mut();
            self.check(create(&mut opts), "CreateSessionOptions")?;
            let set_threads: unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void =
                std::mem::transmute(self.slot(FP_SET_INTRA_THREADS));
            self.check(set_threads(opts, threads.max(1) as i32), "SetIntraOpNumThreads")?;
            let set_opt: unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void =
                std::mem::transmute(self.slot(FP_SET_GRAPH_OPT));
            self.check(set_opt(opts, 99), "SetSessionGraphOptimizationLevel")?;
            if low_memory {
                let no_arena: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
                    std::mem::transmute(self.slot(FP_DISABLE_CPU_MEM_ARENA));
                self.check(no_arena(opts), "DisableCpuMemArena")?;
                let no_pattern: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
                    std::mem::transmute(self.slot(FP_DISABLE_MEM_PATTERN));
                self.check(no_pattern(opts), "DisableMemPattern")?;
                let set_inter: unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void =
                    std::mem::transmute(self.slot(FP_SET_INTER_THREADS));
                self.check(set_inter(opts, 1), "SetInterOpNumThreads")?;
            }
            Ok(opts)
        }
    }

    fn create_session(&self, env: *mut c_void, model: &Path, opts: *mut c_void) -> Result<*mut c_void> {
        let path = CString::new(model.to_string_lossy().to_string())
            .map_err(|_| crate::util::LogicError::new("E_ENGINE", "invalid model path", ""))?;
        unsafe {
            let f: unsafe extern "C" fn(
                *mut c_void,
                *const c_char,
                *mut c_void,
                *mut *mut c_void,
            ) -> *mut c_void = std::mem::transmute(self.slot(FP_CREATE_SESSION));
            let mut session: *mut c_void = std::ptr::null_mut();
            self.check(f(env, path.as_ptr(), opts, &mut session), "CreateSession")?;
            Ok(session)
        }
    }

    fn allocator(&self) -> Result<*mut c_void> {
        unsafe {
            let f: unsafe extern "C" fn(*mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(FP_GET_ALLOCATOR));
            let mut alloc: *mut c_void = std::ptr::null_mut();
            self.check(f(&mut alloc), "GetAllocatorWithDefaultOptions")?;
            Ok(alloc)
        }
    }

    fn output_name(&self, session: *mut c_void, alloc: *mut c_void) -> Result<CString> {
        unsafe {
            let f: unsafe extern "C" fn(
                *mut c_void,
                usize,
                *mut c_void,
                *mut *mut c_char,
            ) -> *mut c_void = std::mem::transmute(self.slot(FP_SESSION_OUTPUT_NAME));
            let mut name: *mut c_char = std::ptr::null_mut();
            self.check(f(session, 0, alloc, &mut name), "SessionGetOutputName")?;
            Ok(CStr::from_ptr(name).into())
        }
    }

    fn cpu_memory(&self) -> Result<*mut c_void> {
        unsafe {
            let f: unsafe extern "C" fn(i32, i32, *mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(69));
            let mut mem: *mut c_void = std::ptr::null_mut();
            self.check(f(1, 0, &mut mem), "CreateCpuMemoryInfo")?;
            Ok(mem)
        }
    }

    fn tensor_i64(&self, mem: *mut c_void, data: &mut [i64], shape: &[i64]) -> Result<*mut c_void> {
        self.tensor(mem, data.as_mut_ptr() as *mut c_void, data.len() * 8, shape, ONNX_INT64)
    }

    fn tensor_f32(&self, mem: *mut c_void, data: &mut [f32], shape: &[i64]) -> Result<*mut c_void> {
        self.tensor(mem, data.as_mut_ptr() as *mut c_void, data.len() * 4, shape, ONNX_FLOAT)
    }

    fn tensor(&self, mem: *mut c_void, data: *mut c_void, len: usize, shape: &[i64], kind: i32) -> Result<*mut c_void> {
        unsafe {
            let f: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                usize,
                *const i64,
                usize,
                i32,
                *mut *mut c_void,
            ) -> *mut c_void = std::mem::transmute(self.slot(FP_CREATE_TENSOR_WITH_DATA));
            let mut value: *mut c_void = std::ptr::null_mut();
            self.check(
                f(mem, data, len, shape.as_ptr(), shape.len(), kind, &mut value),
                "CreateTensorWithDataAsOrtValue",
            )?;
            Ok(value)
        }
    }

    fn run(
        &self,
        session: *mut c_void,
        names: &[CString],
        values: &[*mut c_void],
        output: &CString,
    ) -> Result<*mut c_void> {
        let name_ptrs: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
        let value_ptrs: Vec<*const c_void> = values.iter().map(|v| *v as *const c_void).collect();
        let out_names: [*const c_char; 1] = [output.as_ptr()];
        unsafe {
            let f: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *const *const c_char,
                *const *const c_void,
                usize,
                *const *const c_char,
                usize,
                *mut *mut c_void,
            ) -> *mut c_void = std::mem::transmute(self.slot(FP_RUN));
            let mut out: *mut c_void = std::ptr::null_mut();
            self.check(
                f(
                    session,
                    std::ptr::null_mut(),
                    name_ptrs.as_ptr(),
                    value_ptrs.as_ptr(),
                    names.len(),
                    out_names.as_ptr(),
                    1,
                    &mut out,
                ),
                "Run",
            )?;
            Ok(out)
        }
    }

    fn output_samples(&self, value: *mut c_void) -> Result<Vec<f32>> {
        unsafe {
            let shape_f: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(FP_GET_TENSOR_TYPE_AND_SHAPE));
            let mut info: *mut c_void = std::ptr::null_mut();
            self.check(shape_f(value, &mut info), "GetTensorTypeAndShape")?;
            let count_f: unsafe extern "C" fn(*mut c_void, *mut usize) -> *mut c_void =
                std::mem::transmute(self.slot(FP_GET_TENSOR_SHAPE_ELEMENT_COUNT));
            let mut count = 0usize;
            self.check(count_f(info, &mut count), "GetTensorShapeElementCount")?;
            if count == 0 {
                return fail("E_ENGINE", "model returned no samples", "");
            }
            let data_f: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void =
                std::mem::transmute(self.slot(FP_GET_TENSOR_MUTABLE_DATA));
            let mut data: *mut c_void = std::ptr::null_mut();
            self.check(data_f(value, &mut data), "GetTensorMutableData")?;
            let samples = std::slice::from_raw_parts(data as *const f32, count).to_vec();
            let release_info: unsafe extern "C" fn(*mut c_void) =
                std::mem::transmute(self.slot(99));
            release_info(info);
            Ok(samples)
        }
    }

    fn check(&self, status: *mut c_void, what: &str) -> Result<()> {
        if status.is_null() {
            return Ok(());
        }
        unsafe {
            let get: unsafe extern "C" fn(*mut c_void) -> *const c_char =
                std::mem::transmute(self.slot(FP_GET_ERROR_MESSAGE));
            let msg = get(status);
            let text = if msg.is_null() {
                "unknown error".to_string()
            } else {
                CStr::from_ptr(msg).to_string_lossy().to_string()
            };
            let release: unsafe extern "C" fn(*mut c_void) =
                std::mem::transmute(self.slot(FP_RELEASE_STATUS));
            release(status);
            fail("E_ENGINE", format!("ONNX Runtime {what} failed"), text)
        }
    }

    fn releases(&self) {
        let _ = self.slot(FP_RELEASE_ENV);
    }
}

impl Drop for OrtApi {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        unsafe {
            let close: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute({
                let s = CString::new("dlclose").unwrap();
                dlsym(self.handle, s.as_ptr())
            });
            if !self.api.is_null() {
                close(self.handle);
            }
        }
    }
}

// ── text → phoneme ids ─────────────────────────────────────────────────────

fn phonemize(text: &str, language: &str, config: &Value) -> Result<String> {
    let Some(bin) = espeak_binary(config) else {
        return fail("E_ENGINE", "espeak-ng is needed for phonemization", "pkg install espeak-ng");
    };
    let mut child = Command::new(bin)
        .args(["-q", "--ipa", "--sep=|", "-v", language])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| crate::util::LogicError::new("E_ENGINE", format!("espeak-ng could not run: {e}"), "pkg install espeak-ng"))?;
    use std::io::Write;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| crate::util::LogicError::new("E_ENGINE", format!("espeak-ng failed: {e}"), ""))?;
    let ipa = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if ipa.is_empty() {
        return fail(
            "E_ENGINE",
            format!("espeak-ng could not phonemize: {}", preview(text)),
            format!("check the voice language \"{language}\""),
        );
    }
    Ok(ipa)
}

fn piper_ids(ipa: &str, map: &Value) -> Vec<i64> {
    let pad = map
        .get("_")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let space_ids: Vec<i64> = map
        .get(" ")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_else(|| vec![3]);
    let mut tokens: Vec<i64> = Vec::new();
    for (index, word) in ipa.split_whitespace().enumerate() {
        if index > 0 {
            tokens.extend(space_ids.iter().copied());
        }
        for segment in word.split('|') {
            for ch in segment.chars() {
                let key = ch.to_string();
                if let Some(list) = map.get(&key).and_then(|v| v.as_array()) {
                    tokens.extend(list.iter().filter_map(|v| v.as_i64()));
                }
            }
        }
    }
    let mut ids = vec![1i64];
    for id in tokens {
        ids.push(pad);
        ids.push(id);
    }
    ids.push(pad);
    ids.push(2);
    ids
}

fn kokoro_merged(ipa: &str) -> String {
    ipa.replace(['\u{0361}', '\u{035c}'], "")
        .replace("dʒ", "ʤ")
        .replace("tʃ", "ʧ")
}

fn kokoro_word_ids(word: &str, vocab: &Value) -> Vec<i64> {
    let mut ids = Vec::new();
    for ch in word.chars() {
        let key = ch.to_string();
        if let Some(id) = vocab.get(&key).and_then(|v| v.as_i64()) {
            ids.push(id);
        }
    }
    ids
}

pub fn kokoro_groups(ipa: &str, vocab: &Value, text: &str, limit: usize) -> Vec<Vec<i64>> {
    let merged = kokoro_merged(ipa);
    let words: Vec<&str> = merged.split_whitespace().collect();
    let space = vocab.get(" ").and_then(|v| v.as_i64());
    let mut groups: Vec<Vec<i64>> = Vec::new();
    let mut current: Vec<i64> = Vec::new();
    let mut length = 2usize;
    let mut flush = |current: &mut Vec<i64>, groups: &mut Vec<Vec<i64>>, length: &mut usize| {
        if !current.is_empty() {
            groups.push(std::mem::take(current));
        }
        *length = 2;
    };
    for word in words {
        let ids = kokoro_word_ids(word, vocab);
        if ids.is_empty() {
            continue;
        }
        if ids.len() + 2 > limit {
            flush(&mut current, &mut groups, &mut length);
            let step = limit.saturating_sub(2).max(1);
            let mut i = 0;
            while i < ids.len() {
                let end = (i + step).min(ids.len());
                groups.push(ids[i..end].to_vec());
                i = end;
            }
            continue;
        }
        let sep = if !current.is_empty() && space.is_some() { 1 } else { 0 };
        if length + sep + ids.len() > limit {
            flush(&mut current, &mut groups, &mut length);
        }
        if !current.is_empty() {
            if let Some(sp) = space {
                current.push(sp);
                length += 1;
            }
        }
        current.extend(ids.iter().copied());
        length += ids.len();
    }
    flush(&mut current, &mut groups, &mut length);
    if groups.is_empty() {
        return groups;
    }
    if let Some(punct) = text.trim().chars().last() {
        if matches!(punct, '.' | ';' | ':' | ',' | '!' | '?' | '—' | '…') {
            if let Some(id) = vocab.get(&punct.to_string()).and_then(|v| v.as_i64()) {
                if let Some(last) = groups.last_mut() {
                    if last.len() + 2 <= limit {
                        last.push(id);
                    }
                }
            }
        }
    }
    groups
        .into_iter()
        .map(|ids| {
            let mut out = vec![0i64];
            out.extend(ids);
            out.push(0);
            out
        })
        .collect()
}

// ── wav output ─────────────────────────────────────────────────────────────

fn write_wav(path: &Path, samples: &[f32], rate: u32, lead_ms: u32, tail_ms: u32) -> Result<()> {
    let lead = (rate as u64 * lead_ms as u64 / 1000) as usize;
    let tail = (rate as u64 * tail_ms as u64 / 1000) as usize;
    let total = samples.len() + lead + tail;
    let data_bytes = (total * 2) as u32;
    let mut out = Vec::with_capacity(44 + total * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for _ in 0..lead {
        out.extend_from_slice(&0i16.to_le_bytes());
    }
    for s in samples {
        let mut v = *s;
        if !v.is_finite() {
            v = 0.0;
        }
        v = v.clamp(-1.0, 1.0);
        out.extend_from_slice(&((v * 32767.0).round() as i16).to_le_bytes());
    }
    for _ in 0..tail {
        out.extend_from_slice(&0i16.to_le_bytes());
    }
    fs::write(path, out).map_err(|e| crate::util::io_err("cannot write native audio", e))?;
    Ok(())
}

// ── engines ────────────────────────────────────────────────────────────────

fn read_json(path: &Path) -> Option<Value> {
    fs::read_to_string(path).ok().and_then(|t| json::parse(&t).ok())
}

fn device_args(_config: &Value) -> Vec<String> {
    // GPU providers are optional; the CPU path is always available.
    Vec::new()
}

pub fn synth_vits(req: &SynthRequest) -> Result<()> {
    let Some(model) = req.voice.path.clone() else {
        return fail("E_NO_VOICE", "voice model not found", "run: logic-audio voices");
    };
    if !model.exists() {
        return fail(
            "E_NO_VOICE",
            format!("voice model not found: {}", model.display()),
            "run: logic-audio voices",
        );
    }
    let status = native_status(req.config);
    let Some(ort_loc) = status.ort else {
        return fail("E_ENGINE", status.reason, status.hint);
    };
    let meta_path = req
        .voice
        .config_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{}.json", model.to_string_lossy())));
    let Some(meta) = read_json(&meta_path) else {
        return fail(
            "E_ENGINE",
            format!("voice metadata is missing or invalid: {}", meta_path.display()),
            "re-install the voice model",
        );
    };
    let language = meta
        .get("espeak")
        .and_then(|v| v.get("voice"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if req.voice.language.is_empty() {
                "en-us".into()
            } else {
                req.voice.language.clone()
            }
        });
    let sample_rate = if req.voice.sample_rate > 0.0 {
        req.voice.sample_rate
    } else {
        meta.get("audio")
            .and_then(|v| v.get("sample_rate"))
            .and_then(|v| v.as_f64())
            .unwrap_or(22050.0)
    };
    let id_map = meta
        .get("phoneme_id_map")
        .cloned()
        .unwrap_or_else(|| json::o(vec![]));
    let ipa = phonemize(req.text, &language, req.config)?;
    let ids = piper_ids(&ipa, &id_map);
    if ids.len() < 3 {
        return fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");
    }
    ensure_dir(req.work_dir)?;
    let threads = nested_num(req.config, "native", "threads", 2.0) as i64;
    let low_memory = nested_bool(req.config, "native", "lowMemory", false);
    let samples = run_vits(&ort_loc, &model, &ids, threads, low_memory)?;
    if samples.is_empty() {
        return fail("E_ENGINE", "native engine produced no audio", "");
    }
    write_wav(req.out_file, &samples, sample_rate as u32, 80, 100)?;
    if file_size(req.out_file) == 0 {
        return fail("E_ENGINE", "native engine produced no audio", "");
    }
    Ok(())
}

fn run_vits(ort_loc: &OrtLocation, model: &Path, ids: &[i64], threads: i64, low_memory: bool) -> Result<Vec<f32>> {
    let api = OrtApi::open(ort_loc)?;
    unsafe {
        let env = api.create_env()?;
        let opts = api.create_session_options(threads, low_memory)?;
        let session = api.create_session(env, model, opts)?;
        let mut input: Vec<i64> = ids.to_vec();
        let mut len = vec![ids.len() as i64];
        let mut scales = vec![0.667f32, 1.0f32, 0.8f32];
        let mem = api.cpu_memory()?;
        let v_input = api.tensor_i64(mem, &mut input, &[1, ids.len() as i64])?;
        let v_len = api.tensor_i64(mem, &mut len, &[1])?;
        let v_scales = api.tensor_f32(mem, &mut scales, &[3])?;
        let names = vec![
            CString::new("input").unwrap(),
            CString::new("input_lengths").unwrap(),
            CString::new("scales").unwrap(),
        ];
        let alloc = api.allocator()?;
        let out_name = api.output_name(session, alloc)?;
        let output = api.run(session, &names, &[v_input, v_len, v_scales], &out_name)?;
        let samples = api.output_samples(output)?;
        let release_value: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(api.slot(FP_RELEASE_VALUE));
        release_value(output);
        release_value(v_input);
        release_value(v_len);
        release_value(v_scales);
        let release_mem: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(api.slot(FP_RELEASE_MEMORY_INFO));
        release_mem(mem);
        let release_session: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(api.slot(FP_RELEASE_SESSION));
        release_session(session);
        let release_opts: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(api.slot(FP_RELEASE_SESSION_OPTIONS));
        release_opts(opts);
        let release_env: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(api.slot(FP_RELEASE_ENV));
        release_env(env);
        api.releases();
        trim_after_release();
        Ok(samples)
    }
}

/// Return allocator pages after a session is gone so the next chunk starts
/// from the same low RSS instead of accumulating arena slack.
fn trim_after_release() {
    if crate::util::trim_memory() && std::env::var("LOGIC_AUDIO_DEBUG").is_ok() {
        eprintln!("native: released free allocator pages");
    }
}

fn kokoro_tokenizer(model: &Path) -> Result<Value> {
    let dir = model.parent().unwrap_or(Path::new("."));
    for name in ["tokenizer.json", "config.json"] {
        let file = dir.join(name);
        if !file.exists() {
            continue;
        }
        if let Some(data) = read_json(&file) {
            if let Some(vocab) = data
                .get("model")
                .and_then(|m| m.get("vocab"))
                .filter(|v| v.is_object())
            {
                return Ok(vocab.clone());
            }
        }
    }
    fail(
        "E_ENGINE",
        format!("Kokoro tokenizer not found next to {}", model.display()),
        "re-run: logic-audio voices --install kokoro",
    )
}

fn kokoro_language(voice: &crate::voices::Voice, config: &Value) -> String {
    if !voice.language.is_empty() {
        return voice.language.clone();
    }
    let prefix = voice.name.split('_').next().unwrap_or("");
    let fallback_language = nested_str(config, "kokoro", "language");
    match prefix {
        "af" | "am" => "en-us",
        "bf" | "bm" => "en-gb",
        "ef" | "em" => "es",
        "ff" => "fr",
        "hf" | "hm" => "hi",
        "if" | "im" => "it",
        "jf" | "jm" => "ja",
        "pf" | "pm" => "pt-br",
        "zf" | "zm" => "zh",
        _ => fallback_language.as_deref().unwrap_or("en-us"),
    }
    .to_string()
}

pub fn synth_kokoro(req: &SynthRequest) -> Result<()> {
    let Some(model) = req.voice.path.clone() else {
        return fail("E_NO_VOICE", "Kokoro model not found", "run: logic-audio voices --install kokoro");
    };
    let Some(style) = req.voice.style_path.clone() else {
        return fail("E_NO_VOICE", "Kokoro style vector not found", "run: logic-audio voices --install kokoro");
    };
    if !model.exists() || !style.exists() {
        return fail("E_NO_VOICE", "Kokoro model files are missing", "run: logic-audio voices --install kokoro");
    }
    let status = native_status(req.config);
    let Some(ort_loc) = status.ort else {
        return fail("E_ENGINE", status.reason, status.hint);
    };
    let vocab = kokoro_tokenizer(&model)?;
    ensure_dir(req.work_dir)?;
    let language = kokoro_language(req.voice, req.config);
    let ipa = phonemize(req.text, &language, req.config)?;
    let groups = kokoro_groups(&ipa, &vocab, req.text, KOKORO_LIMIT);
    if groups.is_empty() {
        return fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");
    }
    let sample_rate = if req.voice.sample_rate > 0.0 { req.voice.sample_rate } else { 24000.0 };
    let threads = nested_num(req.config, "kokoro", "threads", 4.0) as i64;
    let low_memory = nested_bool(req.config, "kokoro", "lowMemory", false)
        || {
            let n = model.file_name().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            n.contains("fp16") || n.contains("fp32") || n == "model.onnx" || n.contains("uint8f16") || n.contains("q8f16")
        };
    let style_bytes = fs::read(&style)
        .map_err(|e| crate::util::io_err(&format!("cannot read style {}", style.display()), e))?;
    // One warm ONNX session per run: loading the 92 MB Kokoro graph for every
    // sub-chunk used to dominate long renders and multiply peak RSS.
    with_kokoro_session(&ort_loc, &model, threads, low_memory, |session| {
        if groups.len() == 1 {
            session.synthesize(&style_bytes, &groups[0], sample_rate, req.out_file)?;
        } else {
            let mut files = Vec::new();
            for (index, ids) in groups.iter().enumerate() {
                let file = req.work_dir.join(format!("kokoro-part-{index}.wav"));
                session.synthesize(&style_bytes, ids, sample_rate, &file)?;
                files.push(file);
            }
            crate::audio::concat_wavs(&files, req.out_file, sample_rate)?;
            for f in files {
                safe_unlink(f);
            }
        }
        Ok(())
    })?;
    if file_size(req.out_file) == 0 {
        return fail("E_ENGINE", "native engine produced no audio", "");
    }
    Ok(())
}

struct KokoroSession {
    api: OrtApi,
    env: *mut c_void,
    opts: *mut c_void,
    session: *mut c_void,
}

struct CachedKokoro {
    model: PathBuf,
    threads: i64,
    low_memory: bool,
    session: KokoroSession,
}

std::thread_local! {
    static KOKORO_CACHE: RefCell<Option<CachedKokoro>> = const { RefCell::new(None) };
}

/// Reuse one ONNX session for every chunk rendered on this thread, reloading
/// only when the model or its thread/memory settings change.
fn with_kokoro_session<T>(
    ort_loc: &OrtLocation,
    model: &Path,
    threads: i64,
    low_memory: bool,
    run: impl FnOnce(&KokoroSession) -> Result<T>,
) -> Result<T> {
    KOKORO_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let reusable = slot
            .as_ref()
            .map(|c| c.model == model && c.threads == threads && c.low_memory == low_memory)
            .unwrap_or(false);
        if !reusable {
            // Drop the previous graph first; its Drop purges allocator pages.
            *slot = None;
            let session = KokoroSession::open(ort_loc, model, threads, low_memory)?;
            *slot = Some(CachedKokoro {
                model: model.to_path_buf(),
                threads,
                low_memory,
                session,
            });
        }
        let cached = slot.as_ref().expect("kokoro session is cached");
        run(&cached.session)
    })
}

impl KokoroSession {
    fn open(
        ort_loc: &OrtLocation,
        model: &Path,
        threads: i64,
        low_memory: bool,
    ) -> Result<Self> {
        let api = OrtApi::open(ort_loc)?;
        let env = api.create_env()?;
        let opts = match api.create_session_options(threads, low_memory) {
            Ok(opts) => opts,
            Err(e) => {
                unsafe { release_ort(&api, FP_RELEASE_ENV, env) };
                return Err(e);
            }
        };
        match api.create_session(env, model, opts) {
            Ok(session) => Ok(KokoroSession { api, env, opts, session }),
            Err(e) => {
                unsafe {
                    release_ort(&api, FP_RELEASE_SESSION_OPTIONS, opts);
                    release_ort(&api, FP_RELEASE_ENV, env);
                }
                Err(e)
            }
        }
    }

    fn synthesize(
        &self,
        style_bytes: &[u8],
        ids: &[i64],
        sample_rate: f64,
        out_file: &Path,
    ) -> Result<()> {
        if ids.len() <= 2 {
            return fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");
        }
        let count = style_bytes.len() / 4;
        if count < 256 {
            return fail("E_ENGINE", "style file is too small", "");
        }
        let rows = count / 256;
        let mut row = (ids.len().saturating_sub(2)).min(rows.saturating_sub(1));
        if row >= rows {
            row = rows.saturating_sub(1);
        }
        let offset = row * 256 * 4;
        let mut style_vec: Vec<f32> = style_bytes[offset..offset + 256 * 4]
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let mut speed_vec = vec![1.0f32];

        let api = &self.api;
        unsafe {
            let mut input: Vec<i64> = ids.to_vec();
            let mem = api.cpu_memory()?;
            let v_input = api.tensor_i64(mem, &mut input, &[1, ids.len() as i64])?;
            let v_style = api.tensor_f32(mem, &mut style_vec, &[1, 256])?;
            let v_speed = api.tensor_f32(mem, &mut speed_vec, &[1])?;
            let names = vec![
                CString::new("input_ids").unwrap(),
                CString::new("style").unwrap(),
                CString::new("speed").unwrap(),
            ];
            let alloc = api.allocator()?;
            let out_name = api.output_name(self.session, alloc)?;
            let output = api.run(self.session, &names, &[v_input, v_style, v_speed], &out_name)?;
            let samples = api.output_samples(output)?;
            release_ort(api, FP_RELEASE_VALUE, output);
            release_ort(api, FP_RELEASE_VALUE, v_input);
            release_ort(api, FP_RELEASE_VALUE, v_style);
            release_ort(api, FP_RELEASE_VALUE, v_speed);
            release_ort(api, FP_RELEASE_MEMORY_INFO, mem);
            write_wav(out_file, &samples, sample_rate as u32, 80, 100)?;
        }
        // The session stays warm, but free heap pages are handed back so a
        // long chunked render does not creep upward between groups.
        trim_after_release();
        Ok(())
    }
}

impl Drop for KokoroSession {
    fn drop(&mut self) {
        unsafe {
            release_ort(&self.api, FP_RELEASE_SESSION, self.session);
            release_ort(&self.api, FP_RELEASE_SESSION_OPTIONS, self.opts);
            release_ort(&self.api, FP_RELEASE_ENV, self.env);
        }
        trim_after_release();
    }
}

/// Call one of the ORT release functions. Kept in one place so every raw
/// session/environment allocation is released before the library unloads.
unsafe fn release_ort(api: &OrtApi, slot: usize, ptr: *mut c_void) {
    let release: unsafe extern "C" fn(*mut c_void) =
        std::mem::transmute(api.slot(slot));
    release(ptr);
}

fn preview(text: &str) -> String {
    let s = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 60 {
        s.chars().take(57).collect::<String>() + "…"
    } else {
        s
    }
}

#[allow(dead_code)]
fn _keep(_: &c_void) {
    let _ = random_hex;
    let _ = device_args;
}
