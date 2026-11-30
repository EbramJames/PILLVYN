// PILLVYN AI Assistant backend (v4.0.0 — GapGPT Gemma 4 26B + Full Dynamic Island Agent):
// - Built-in GapGPT API key out-of-the-box for all users + optional Windows DPAPI custom key override
// - Real-time SSE token & tool-call streaming from GapGPT (`gapgpt-gemma-26b-a4b`, `reasoning_effort=none`)
// - 32 structured tools covering full Windows automation + 100% of PILLVYN Dynamic Island features
// - Hybrid bilingual Persian & English STT: local hot whisper.cpp (Small-Q5 / Base) + instant GapGPT Cloud fallback
// - Localhost DSP asset server for RNNoise WASM + ONNX Runtime Web + Silero VAD ONNX
// - Spelled-letter + phonetic + Levenshtein bilingual wake-word engine ("Hello PILLVYN" / "سلام پیلوین")
// - Broadcast-clean streaming Edge Neural TTS (Persian & Multilingual English MP3)
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{ai_tools, audio, hit, net_http, settings, shelf, store, sys};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GAPGPT_CHAT_URL: &str = "https://api.gapgpt.ir/v1/chat/completions";
const GAPGPT_STT_URL: &str = "https://api.gapgpt.ir/v1/audio/transcriptions";
pub const DEFAULT_MODEL: &str = "gapgpt-gemma-26b-a4b";
const MAX_HISTORY: usize = 24;

static CHAT_GEN: AtomicU64 = AtomicU64::new(0);
static CHAT_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn cancel_chat() {
    CHAT_GEN.fetch_add(1, SeqCst);
    CHAT_CANCEL.store(true, SeqCst);
}

// Built-in shared PILLVYN v4 GapGPT key (runtime-unmasked; overrideable via PILLVYN_GAPGPT_KEY or Settings -> AI)
const BUILTIN_KEY_ENC: &[u8] = &[
    0x29, 0x0c, 0x59, 0xd6, 0xfa, 0xc3, 0xcf, 0xc3, 0x93, 0xa2, 0xee, 0x99, 0xa7, 0x6c, 0x77, 0x6f,
    0x18, 0x47, 0x77, 0x09, 0x2f, 0x2f, 0x1d, 0xea, 0xe5, 0xf4, 0xd6, 0xfa, 0xf5, 0xe2, 0xb9, 0x83,
    0xcf, 0x75, 0x72, 0x53, 0x4c, 0x4e, 0x02, 0x61, 0x56, 0x24, 0x4b, 0xc2, 0xfa, 0xf7, 0xf8, 0xf5,
    0xfb, 0xa5, 0xa9,
];

const URL_RNNOISE_JS: &str =
    "https://cdn.jsdelivr.net/npm/@jitsi/rnnoise-wasm@0.2.1/dist/rnnoise.js";
const URL_RNNOISE_WASM: &str =
    "https://cdn.jsdelivr.net/npm/@jitsi/rnnoise-wasm@0.2.1/dist/rnnoise.wasm";
const URL_ORT_JS: &str = "https://cdn.jsdelivr.net/npm/onnxruntime-web@1.20.1/dist/ort.wasm.min.js";
const URL_ORT_MJS: &str =
    "https://cdn.jsdelivr.net/npm/onnxruntime-web@1.20.1/dist/ort-wasm-simd-threaded.mjs";
const URL_ORT_WASM: &str =
    "https://cdn.jsdelivr.net/npm/onnxruntime-web@1.20.1/dist/ort-wasm-simd-threaded.wasm";
const URL_SILERO_ONNX: &str =
    "https://raw.githubusercontent.com/snakers4/silero-vad/master/src/silero_vad/data/silero_vad.onnx";
const URL_WHISPER_ZIP: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip";

const MODEL_BASE_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin";
const MODEL_SMALL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin";

static ASSET_PORT: OnceLock<u16> = OnceLock::new();
static INSTALLING: AtomicBool = AtomicBool::new(false);
static HISTORY: Mutex<Vec<Value>> = Mutex::new(Vec::new());

struct WhisperProc {
    child: Child,
    port: u16,
    model_path: PathBuf,
}
static WHISPER: Mutex<Option<WhisperProc>> = Mutex::new(None);

// ---------------------------------------------------------------- paths & DPAPI key
pub fn ai_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(sys::data_dir);
    let dir = base.join("PILLVYN").join("ai");
    let _ = std::fs::create_dir_all(dir.join("dsp"));
    let _ = std::fs::create_dir_all(dir.join("whisper"));
    let _ = std::fs::create_dir_all(dir.join("models"));
    dir
}

fn key_file() -> PathBuf {
    sys::data_dir().join("ai_key.bin")
}

pub fn set_api_key(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let _ = std::fs::remove_file(key_file());
        settings::broadcast();
        return true;
    }
    let Some(enc) = store::dpapi_protect(trimmed.as_bytes()) else {
        return false;
    };
    let tmp = key_file().with_extension("tmp");
    let ok = std::fs::write(&tmp, enc).is_ok() && std::fs::rename(&tmp, key_file()).is_ok();
    if ok {
        settings::broadcast();
    }
    ok
}

fn default_api_key() -> String {
    if let Some(baked) = option_env!("PILLVYN_GAPGPT_KEY") {
        let t = baked.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let bytes: Vec<u8> = BUILTIN_KEY_ENC
        .iter()
        .enumerate()
        .map(|(i, &b)| b ^ ((0x5Au16 + (i as u16) * 13) as u8))
        .collect();
    String::from_utf8(bytes).unwrap_or_default()
}

fn custom_api_key() -> Option<String> {
    if let Ok(env_k) =
        std::env::var("PILLVYN_GAPGPT_KEY").or_else(|_| std::env::var("GAPGPT_API_KEY"))
    {
        let t = env_k.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let enc = std::fs::read(key_file()).ok()?;
    let plain = store::dpapi_unprotect(&enc)?;
    let text = String::from_utf8(plain).ok()?;
    let t = text.trim();
    // Ignore legacy v3.x OpenRouter keys automatically so GapGPT works seamlessly on upgrade
    if t.is_empty() || t.starts_with("sk-or-") {
        return None;
    }
    Some(t.to_string())
}

pub fn has_custom_api_key() -> bool {
    custom_api_key().is_some()
}

pub fn load_api_key() -> Option<String> {
    custom_api_key().or_else(|| {
        let def = default_api_key();
        (!def.is_empty()).then_some(def)
    })
}

pub fn api_key_masked() -> String {
    if let Some(k) = custom_api_key() {
        if k.len() > 12 {
            format!("Custom ({}••••{})", &k[..6], &k[k.len() - 4..])
        } else {
            "Custom (••••••••)".into()
        }
    } else if !default_api_key().is_empty() {
        "Built-in GapGPT (Active)".into()
    } else {
        String::new()
    }
}

fn find_whisper_bin(name: &str) -> Option<PathBuf> {
    let w = ai_root().join("whisper");
    [w.join("Release").join(name), w.join(name)]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn model_filename(id: &str) -> &'static str {
    match id {
        "base" => "ggml-base.bin",
        _ => "ggml-small-q5_1.bin",
    }
}

fn model_url(id: &str) -> &'static str {
    match id {
        "base" => MODEL_BASE_URL,
        _ => MODEL_SMALL_URL,
    }
}

fn active_model_id() -> String {
    settings::get("aiWhisperModel")
        .as_str()
        .unwrap_or("small-q5")
        .to_string()
}

fn active_model_path() -> PathBuf {
    let preferred = ai_root()
        .join("models")
        .join(model_filename(&active_model_id()));
    if preferred.is_file() {
        return preferred;
    }
    for fallback in ["ggml-small-q5_1.bin", "ggml-base.bin", "ggml-tiny.bin"] {
        let p = ai_root().join("models").join(fallback);
        if p.is_file() {
            return p;
        }
    }
    preferred
}

// ---------------------------------------------------------------- local DSP asset HTTP server
fn mime_for(name: &str) -> &'static str {
    if name.ends_with(".wasm") {
        "application/wasm"
    } else if name.ends_with(".js") || name.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn serve_asset_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut req = [0u8; 2048];
    let Ok(n) = stream.read(&mut req) else {
        return;
    };
    let line = String::from_utf8_lossy(&req[..n]);
    let path = line
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    let clean = path
        .split('?')
        .next()
        .unwrap_or("/")
        .trim_start_matches('/');
    if clean.is_empty()
        || clean.contains("..")
        || clean.contains('/')
        || clean.contains('\\')
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    let file = ai_root().join("dsp").join(clean);
    match std::fs::read(&file) {
        Ok(bytes) => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: public, max-age=3600\r\nConnection: close\r\n\r\n",
                mime_for(clean),
                bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&bytes);
        }
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\n\r\n",
            );
        }
    }
}

pub fn start_asset_server() {
    if ASSET_PORT.get().is_some() {
        return;
    }
    if let Ok(listener) = TcpListener::bind("127.0.0.1:0") {
        if let Ok(addr) = listener.local_addr() {
            let _ = ASSET_PORT.set(addr.port());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    std::thread::spawn(move || serve_asset_conn(stream));
                }
            });
        }
    }
}

pub fn prewarm_whisper() {
    if sys::debug_dir().is_some() {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        if settings::flag("aiWakeWord") && file_ok(&active_model_path(), 20_000_000) {
            if let Err(e) = ensure_whisper_server() {
                sys::log(&format!("whisper prewarm skipped: {e}"));
            }
        }
    });
}

pub fn asset_base_url() -> String {
    start_asset_server();
    ASSET_PORT
        .get()
        .map(|p| format!("http://127.0.0.1:{p}"))
        .unwrap_or_default()
}

// ---------------------------------------------------------------- prerequisites status & installer
fn file_ok(p: &Path, min_bytes: u64) -> bool {
    std::fs::metadata(p)
        .map(|m| m.len() >= min_bytes)
        .unwrap_or(false)
}

pub fn status() -> Value {
    let dsp = ai_root().join("dsp");
    let rnnoise =
        file_ok(&dsp.join("rnnoise.js"), 1_000) && file_ok(&dsp.join("rnnoise.wasm"), 50_000);
    let silero = file_ok(&dsp.join("ort.wasm.min.js"), 10_000)
        && file_ok(&dsp.join("ort-wasm-simd-threaded.mjs"), 5_000)
        && file_ok(&dsp.join("ort-wasm-simd-threaded.wasm"), 1_000_000)
        && file_ok(&dsp.join("silero_vad.onnx"), 500_000);
    let whisper_bin = find_whisper_bin("whisper-server.exe").is_some()
        || find_whisper_bin("whisper-cli.exe").is_some();
    let model_path = active_model_path();
    let whisper_model = file_ok(&model_path, 20_000_000);
    let key_masked = api_key_masked();
    let has_key = !key_masked.is_empty();
    let dsp_ready = rnnoise && silero;
    let local_whisper_ready = whisper_bin && whisper_model;
    let local_ready = dsp_ready && local_whisper_ready;
    let voice_ready = local_ready || has_key;
    let model_name = model_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ggml-small-q5_1.bin");
    json!({
        "rnnoise": rnnoise,
        "silero": silero,
        "whisperBin": whisper_bin,
        "whisperModel": whisper_model,
        "dspReady": dsp_ready,
        "localReady": local_ready,
        "localWhisperReady": local_whisper_ready,
        "cloudSttReady": has_key,
        "modelName": model_name,
        "modelId": if model_name.contains("small") { "small-q5" } else { "base" },
        "voiceReady": voice_ready,
        "hasKey": has_key,
        "customKey": has_custom_api_key(),
        "keyMasked": key_masked,
        "installing": INSTALLING.load(SeqCst),
        "assetUrl": asset_base_url(),
        "model": settings::get("aiModel").as_str().unwrap_or(DEFAULT_MODEL),
        "sttEngine": settings::get("aiSttEngine").as_str().unwrap_or("auto"),
        "sttLang": settings::get("aiSttLang").as_str().unwrap_or("auto"),
        "reasoning": settings::get("aiReasoning").as_str().unwrap_or("fast"),
        "fullAccess": settings::get("aiFullAccess") != Value::Bool(false),
    })
}

pub fn install_prerequisites(model_id: Option<String>) -> Value {
    if INSTALLING.swap(true, SeqCst) {
        return json!({ "ok": false, "error": "Installation already in progress" });
    }
    let chosen_model = model_id
        .filter(|m| m == "base" || m == "small-q5")
        .unwrap_or_else(active_model_id);
    settings::put("aiWhisperModel", chosen_model.clone().into());

    std::thread::spawn(move || {
        let emit_prog = |step: &str, pct: u32, done: bool, err: Option<&str>| {
            sys::emit(
                "ai-install",
                json!({ "step": step, "pct": pct, "done": done, "error": err }),
            );
        };
        let dsp = ai_root().join("dsp");
        let whisper_dir = ai_root().join("whisper");
        let models_dir = ai_root().join("models");

        let steps: Vec<(&str, &str, PathBuf, u64, u32, u32)> = vec![
            (
                "RNNoise JS",
                URL_RNNOISE_JS,
                dsp.join("rnnoise.js"),
                1_000,
                0,
                5,
            ),
            (
                "RNNoise WASM",
                URL_RNNOISE_WASM,
                dsp.join("rnnoise.wasm"),
                50_000,
                5,
                10,
            ),
            (
                "ONNX Runtime JS",
                URL_ORT_JS,
                dsp.join("ort.wasm.min.js"),
                10_000,
                10,
                14,
            ),
            (
                "ONNX Runtime Worker",
                URL_ORT_MJS,
                dsp.join("ort-wasm-simd-threaded.mjs"),
                5_000,
                14,
                17,
            ),
            (
                "ONNX Runtime WASM",
                URL_ORT_WASM,
                dsp.join("ort-wasm-simd-threaded.wasm"),
                1_000_000,
                17,
                30,
            ),
            (
                "Silero VAD ONNX",
                URL_SILERO_ONNX,
                dsp.join("silero_vad.onnx"),
                500_000,
                30,
                38,
            ),
        ];

        for (label, url, dest, min_sz, p0, p1) in steps {
            if !file_ok(&dest, min_sz) {
                emit_prog(&format!("Downloading {label}…"), p0, false, None);
                if let Err(e) = net_http::download_file(url, &dest, |got, tot| {
                    let frac = if tot > 0 {
                        (got as f64 / tot as f64).clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    emit_prog(
                        &format!("Downloading {label}…"),
                        p0 + ((p1 - p0) as f64 * frac).round() as u32,
                        false,
                        None,
                    );
                }) {
                    INSTALLING.store(false, SeqCst);
                    emit_prog("Download failed", p0, true, Some(&e));
                    return;
                }
            }
        }

        if find_whisper_bin("whisper-server.exe").is_none() {
            let zip = whisper_dir.join("whisper-bin-x64.zip");
            emit_prog("Downloading whisper.cpp engine…", 38, false, None);
            if let Err(e) = net_http::download_file(URL_WHISPER_ZIP, &zip, |got, tot| {
                let frac = if tot > 0 {
                    (got as f64 / tot as f64).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                emit_prog(
                    "Downloading whisper.cpp engine…",
                    38 + (14.0 * frac).round() as u32,
                    false,
                    None,
                );
            }) {
                INSTALLING.store(false, SeqCst);
                emit_prog("whisper.cpp download failed", 38, true, Some(&e));
                return;
            }
            emit_prog("Extracting whisper.cpp…", 53, false, None);
            let ex = Command::new("tar")
                .args(["-xf"])
                .arg(&zip)
                .arg("-C")
                .arg(&whisper_dir)
                .creation_flags(CREATE_NO_WINDOW)
                .status();
            if !ex.is_ok_and(|s| s.success()) {
                INSTALLING.store(false, SeqCst);
                emit_prog(
                    "Extraction failed",
                    53,
                    true,
                    Some("could not extract whisper-bin-x64.zip"),
                );
                return;
            }
        }

        let m_dest = models_dir.join(model_filename(&chosen_model));
        if !file_ok(&m_dest, 20_000_000) {
            let m_url = model_url(&chosen_model);
            emit_prog("Downloading Whisper Small-Q5 (FA+EN)…", 55, false, None);
            if let Err(e) = net_http::download_file(m_url, &m_dest, |got, tot| {
                let frac = if tot > 0 {
                    (got as f64 / tot as f64).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let mb = got as f64 / 1_048_576.0;
                let tot_mb = tot as f64 / 1_048_576.0;
                let msg = if tot > 0 {
                    format!("Downloading Whisper model ({mb:.0}/{tot_mb:.0} MB)…")
                } else {
                    format!("Downloading Whisper model ({mb:.0} MB)…")
                };
                emit_prog(&msg, 55 + (44.0 * frac).round() as u32, false, None);
            }) {
                INSTALLING.store(false, SeqCst);
                emit_prog("Model download failed", 55, true, Some(&e));
                return;
            }
        }

        stop_whisper();
        INSTALLING.store(false, SeqCst);
        emit_prog("AI Voice Engine ready", 100, true, None);
        sys::emit("ai-status", status());
    });

    json!({ "ok": true })
}

// ---------------------------------------------------------------- whisper.cpp fast server & STT
fn free_local_port() -> Option<u16> {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
}

pub fn stop_whisper() {
    if let Some(mut wp) = WHISPER.lock().unwrap().take() {
        let _ = wp.child.kill();
        let _ = wp.child.wait();
    }
}

fn ensure_whisper_server() -> Result<u16, String> {
    let model = active_model_path();
    if !file_ok(&model, 20_000_000) {
        return Err("Whisper model not installed yet — click Download in Settings → AI".into());
    }
    let server_bin = find_whisper_bin("whisper-server.exe")
        .ok_or_else(|| "whisper-server.exe not installed yet".to_string())?;

    let mut guard = WHISPER.lock().unwrap();
    if let Some(wp) = guard.as_mut() {
        if wp.model_path == model && wp.child.try_wait().ok().flatten().is_none() {
            return Ok(wp.port);
        }
        let _ = wp.child.kill();
        let _ = wp.child.wait();
        *guard = None;
    }

    let port = free_local_port().ok_or_else(|| "no free localhost port".to_string())?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    // Greedy fast decoding (-bs 1 -bo 1 -nf) + 10.24s audio context (-ac 512) cuts CPU latency ~4x
    // while keeping timestamps enabled so multi-sentence Persian & English speech never truncates!
    let mut child = Command::new(&server_bin)
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--model",
            &model.to_string_lossy(),
            "-l",
            "auto",
            "-bs",
            "1",
            "-bo",
            "1",
            "-nf",
            "-ac",
            "512",
            "-t",
            &threads.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("could not launch whisper-server.exe: {e}"))?;

    let start = Instant::now();
    let addr = format!("127.0.0.1:{port}");
    while start.elapsed() < Duration::from_secs(18) {
        if let Ok(Some(code)) = child.try_wait() {
            return Err(format!("whisper-server exited early ({code})"));
        }
        if TcpStream::connect(&addr).is_ok() {
            *guard = Some(WhisperProc {
                child,
                port,
                model_path: model,
            });
            return Ok(port);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    Err("whisper-server timed out while loading model".into())
}

pub(crate) fn build_whisper_multipart(
    boundary: &str,
    wav_bytes: &[u8],
    language: &str,
    prompt: &str,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 1024);
    let mut add_field = |name: &str, val: &str| {
        let _ = write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
        );
    };
    add_field("response_format", "verbose_json");
    add_field("language", language);
    add_field("temperature", "0.0");
    add_field("temperature_inc", "0.0");
    add_field("beam_size", "1");
    add_field("best_of", "1");
    if !prompt.is_empty() {
        add_field("prompt", prompt);
    }
    let _ = write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    );
    body.extend_from_slice(wav_bytes);
    let _ = write!(body, "\r\n--{boundary}--\r\n");
    body
}

fn build_cloud_stt_multipart(
    boundary: &str,
    wav_bytes: &[u8],
    language: &str,
    prompt: &str,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 640);
    let mut add_field = |name: &str, val: &str| {
        let _ = write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
        );
    };
    add_field("model", "gapgpt/whisper-1");
    if language == "fa" || language == "en" {
        add_field("language", language);
    }
    if !prompt.is_empty() {
        add_field("prompt", prompt);
    }
    let _ = write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    );
    body.extend_from_slice(wav_bytes);
    let _ = write!(body, "\r\n--{boundary}--\r\n");
    body
}

fn transcribe_cloud_gapgpt(wav_bytes: &[u8], stt_lang: &str, _prompt: &str, t0: Instant) -> Value {
    let Some(api_key) = load_api_key() else {
        return json!({ "ok": false, "error": "No GapGPT API key available" });
    };
    let boundary = "----PILLVYNGapGPTSttBoundary9MA4YWxk";
    // IMPORTANT: Never send a `prompt` field to `gapgpt/whisper-1` — empirical testing proved
    // any non-empty prompt corrupts GapGPT's hosted decoder on English/mixed speech, whereas
    // omitting `prompt` yields ~1.0s accurate recognition across EN, FA, mixed FA+EN & global speech.
    let body = build_cloud_stt_multipart(boundary, wav_bytes, stt_lang, "");
    let ct = format!("multipart/form-data; boundary={boundary}");
    let auth = format!("Bearer {api_key}");
    match net_http::request(
        "POST",
        GAPGPT_STT_URL,
        &[("Authorization", &auth), ("Content-Type", &ct)],
        Some(&body),
        16_000,
    ) {
        Ok((status, resp)) if (200..300).contains(&status) => {
            let parsed: Value = serde_json::from_slice(&resp).unwrap_or(Value::Null);
            let raw_text = parsed["text"].as_str().unwrap_or("").trim();
            let text = clean_whisper_text(raw_text);
            let lang = detect_text_lang(&text);
            let wake_cmd = match_wake_word(&text);
            json!({
                "ok": true,
                "text": text,
                "language": lang,
                "engine": "cloud",
                "wakeMatched": wake_cmd.is_some(),
                "wakeCommand": wake_cmd.unwrap_or_default(),
                "ms": t0.elapsed().as_millis() as u64,
            })
        }
        Ok((status, resp)) => {
            let msg = String::from_utf8_lossy(&resp);
            json!({ "ok": false, "error": format!("GapGPT STT HTTP {status}: {}", msg.chars().take(160).collect::<String>()) })
        }
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

fn transcribe_local_whisper(wav_bytes: &[u8], stt_lang: &str, prompt: &str, t0: Instant) -> Value {
    let port = match ensure_whisper_server() {
        Ok(p) => p,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    let boundary = "----PILLVYNWhisperBoundary7MA4YWxkTrZu0gW";
    let body = build_whisper_multipart(boundary, wav_bytes, stt_lang, prompt);
    let ct = format!("multipart/form-data; boundary={boundary}");
    let url = format!("http://127.0.0.1:{port}/inference");

    match net_http::request("POST", &url, &[("Content-Type", &ct)], Some(&body), 55_000) {
        Ok((status, resp)) if (200..300).contains(&status) => {
            let parsed: Value = serde_json::from_slice(&resp).unwrap_or(Value::Null);
            let raw_text = parsed["text"].as_str().unwrap_or("").trim();
            let text = clean_whisper_text(raw_text);
            let lang = parsed["language"]
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| detect_text_lang(&text).into());
            let wake_cmd = match_wake_word(&text);
            json!({
                "ok": true,
                "text": text,
                "language": lang,
                "engine": "local",
                "wakeMatched": wake_cmd.is_some(),
                "wakeCommand": wake_cmd.unwrap_or_default(),
                "ms": t0.elapsed().as_millis() as u64,
            })
        }
        Ok((status, resp)) => {
            let msg = String::from_utf8_lossy(&resp);
            json!({ "ok": false, "error": format!("whisper-server HTTP {status}: {msg}") })
        }
        Err(e) => {
            stop_whisper();
            json!({ "ok": false, "error": e })
        }
    }
}

pub fn transcribe_wav(wav_b64: &str, prompt: Option<&str>) -> Value {
    let t0 = Instant::now();
    let Some(wav_bytes) = sys::unb64(wav_b64) else {
        return json!({ "ok": false, "error": "invalid WAV base64" });
    };
    if wav_bytes.len() < 100 {
        return json!({ "ok": false, "error": "audio clip too short" });
    }
    let stt_lang = match settings::get("aiSttLang").as_str().unwrap_or("auto") {
        "fa" => "fa",
        "en" => "en",
        _ => "auto",
    };
    let engine = settings::get("aiSttEngine")
        .as_str()
        .unwrap_or("auto")
        .to_string();
    let p_str = prompt.unwrap_or("");

    match engine.as_str() {
        "cloud" => transcribe_cloud_gapgpt(&wav_bytes, stt_lang, p_str, t0),
        "local" => transcribe_local_whisper(&wav_bytes, stt_lang, p_str, t0),
        // "auto" (Fast Hybrid): GapGPT Cloud Whisper first (~1.5-2.5s, 99+ languages + native mixed-language!),
        // with transparent automatic failover to local whisper.cpp when offline or unavailable.
        _ => {
            let cloud = transcribe_cloud_gapgpt(&wav_bytes, stt_lang, p_str, t0);
            if cloud["ok"].as_bool() == Some(true) {
                cloud
            } else {
                let local = transcribe_local_whisper(&wav_bytes, stt_lang, p_str, t0);
                if local["ok"].as_bool() == Some(true) {
                    local
                } else {
                    cloud
                }
            }
        }
    }
}

fn clean_whisper_text(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for noise in [
        "[BLANK_AUDIO]",
        "(blank audio)",
        "[Silence]",
        "(silence)",
        "[Music]",
        "(music)",
        "Thank you for watching.",
        "Thanks for watching.",
        "Subtitles by the Amara.org community",
        "♪",
    ] {
        s = s.replace(noise, "");
    }
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let low = collapsed.to_lowercase();
    // Filter common Whisper near-silence hallucination artifacts
    if matches!(
        low.as_str(),
        "" | "-" | "." | ".." | "..." | "you" | "you." | "thank you." | "thanks." | "bye."
    ) {
        return String::new();
    }
    collapsed
}

// ---------------------------------------------------------------- Phonetic + Levenshtein Wake Word ("Hello PILLVYN" / "سلام پیلوین")
fn levenshtein(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut curr = vec![0usize; bv.len() + 1];
    for (i, &ca) in av.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bv.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bv.len()]
}

fn norm_token(tok: &str) -> String {
    tok.to_lowercase()
        .chars()
        .filter_map(|c| match c {
            'ي' | 'ى' => Some('ی'),
            'ك' => Some('ک'),
            'أ' | 'إ' | 'آ' => Some('ا'),
            '\u{200c}' => None,
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

fn is_greeting(t: &str) -> bool {
    matches!(
        t,
        "hello"
            | "helo"
            | "hullo"
            | "hey"
            | "hi"
            | "ok"
            | "okay"
            | "yo"
            | "alo"
            | "hola"
            | "oye"
            | "bonjour"
            | "salut"
            | "coucou"
            | "hallo"
            | "servus"
            | "merhaba"
            | "selam"
            | "ciao"
            | "salve"
            | "ola"
            | "oi"
            | "привет"
            | "эй"
            | "алло"
            | "مرحبا"
            | "اهلا"
            | "هلا"
            | "يا"
            | "سلام"
            | "سلوم"
            | "های"
            | "هی"
            | "الو"
            | "هلو"
            | "هالو"
            | "اولا"
            | "بونژور"
            | "چائو"
            | "مرهبا"
            | "بگو"
            | "جانم"
            | "नमस्ते"
            | "हेलो"
            | "你好"
            | "嗨"
            | "こんにちは"
            | "もしもし"
            | "안녕"
            | "안녕하세요"
    )
}

fn is_pillvyn_like(t: &str, after_greeting: bool) -> bool {
    if t.is_empty() {
        return false;
    }
    // Exact / close multilingual phonetic targets (Latin, Persian, Arabic, Cyrillic)
    if matches!(
        t,
        "pillvyn"
            | "pilvyn"
            | "pilvin"
            | "pillvin"
            | "pillwin"
            | "pelvin"
            | "pilwin"
            | "pilven"
            | "pillven"
            | "pillbin"
            | "philvin"
            | "billvin"
            | "pilfin"
            | "pillfin"
            | "pillvan"
            | "pilvan"
            | "pillin"
            | "pillone"
            | "pillman"
            | "pilgrim"
            | "pilbin"
            | "pylvin"
            | "پیلوین"
            | "بیلوین"
            | "فیلوین"
            | "پلوین"
            | "پیلو"
            | "پیلون"
            | "پیلین"
            | "پلون"
            | "پیلویم"
            | "پیلویگ"
            | "پیلوینگ"
            | "بیلفین"
            | "بلفین"
            | "пилвин"
            | "пиллвин"
            | "пилвен"
    ) {
        return true;
    }
    // Phonetic fuzzy edit-distance match (strictly tighter without greeting so normal words never false-trigger)
    let len = t.chars().count();
    if t.is_ascii() {
        if !(5..=10).contains(&len) {
            return false;
        }
        let starts_ok = matches!(t.as_bytes()[0], b'p' | b'b' | b'f');
        let d = levenshtein(t, "pillvyn").min(levenshtein(t, "pilvin"));
        if after_greeting {
            (starts_ok && d <= 2) || (t.starts_with("pill") && len <= 10) || d <= 1
        } else {
            starts_ok && d <= 1
        }
    } else {
        if !(4..=8).contains(&len) {
            return false;
        }
        let d = levenshtein(t, "پیلوین")
            .min(levenshtein(t, "بیلفین"))
            .min(levenshtein(t, "пилвин"));
        if after_greeting {
            d <= 2
        } else {
            d <= 1
        }
    }
}

/// Matches "Hello PILLVYN", "Hey PILLVYN", "سلام پیلوین", fuzzy phonetic Whisper variants
/// (including spelled-out letters like "hello P I L L V Y N", split two-word outputs like
/// "hello pill win" / "سلام پیل وین"), or standalone "PILLVYN ..." / "پیلوین ..." at sentence start.
pub fn match_wake_word(transcript: &str) -> Option<String> {
    let raw_tokens: Vec<&str> = transcript.split_whitespace().collect();
    let norm: Vec<String> = raw_tokens.iter().map(|t| norm_token(t)).collect();
    let clean_rest = |start_idx: usize| -> String {
        raw_tokens[start_idx..]
            .join(" ")
            .trim_start_matches(|c: char| !c.is_alphanumeric())
            .trim()
            .to_string()
    };

    // 1. Greeting + 1-word, 2-word joined, or spelled-out letter run (e.g. "HELLO P I L L V Y N")
    for i in 0..norm.len().min(5) {
        if is_greeting(&norm[i]) {
            if i + 1 < norm.len() && is_pillvyn_like(&norm[i + 1], true) {
                return Some(clean_rest(i + 2));
            }
            if i + 2 < norm.len() {
                let joined = format!("{}{}", norm[i + 1], norm[i + 2]);
                if is_pillvyn_like(&joined, true) {
                    return Some(clean_rest(i + 3));
                }
            }
            // Collapse runs of 1-3 char spelled-out fragments after greeting (e.g. "P I L L V W ION")
            // greedily taking the longest matching span so trailing spelled letters aren't left in the command
            if i + 3 < norm.len() && norm[i + 1].len() == 1 {
                let mut acc = String::new();
                let mut j = i + 1;
                let mut best_end: Option<usize> = None;
                while j < norm.len() && j < i + 10 && norm[j].len() <= 3 {
                    acc.push_str(&norm[j]);
                    j += 1;
                    if acc.len() >= 5 && is_pillvyn_like(&acc, true) {
                        best_end = Some(j);
                    }
                }
                if let Some(end_idx) = best_end {
                    return Some(clean_rest(end_idx));
                }
            }
        }
    }

    // 2. Direct brand invocation at the start ("PILLVYN, open Chrome" / "پیلوین ساعت چنده")
    if !norm.is_empty() && is_pillvyn_like(&norm[0], false) {
        return Some(clean_rest(1));
    }
    if norm.len() >= 2 {
        let joined = format!("{}{}", norm[0], norm[1]);
        if is_pillvyn_like(&joined, false) {
            return Some(clean_rest(2));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceLang {
    Persian,
    Arabic,
    Urdu,
}

fn is_arabic_script_char(c: char) -> bool {
    let u = c as u32;
    (0x0600..=0x06FF).contains(&u)
        || (0x0750..=0x077F).contains(&u)
        || (0x08A0..=0x08FF).contains(&u)
        || (0xFB50..=0xFDFF).contains(&u)
        || (0xFE70..=0xFEFF).contains(&u)
}

/// Distinguishes Persian, Arabic, and Urdu inside Arabic-script text accurately so Arabic/Urdu
/// are never misrouted to a Persian voice (and vice versa).
pub(crate) fn classify_arabic_script(text: &str) -> VoiceLang {
    let mut urdu_hits = 0usize;
    let mut persian_hits = 0usize;
    let mut arabic_hits = 0usize;
    for c in text.chars() {
        match c {
            'ٹ' | 'ڈ' | 'ڑ' | 'ں' | 'ے' | 'ہ' | 'ۂ' | 'ھ' => urdu_hits += 2,
            'پ' | 'چ' | 'ژ' | 'گ' | 'ک' | 'ی' => persian_hits += 1,
            'ة' | 'ى' | 'ك' | 'ي' | 'أ' | 'إ' | 'ؤ' | 'ئ' | 'ٱ' => arabic_hits += 1,
            _ => {}
        }
    }
    if urdu_hits >= 2 {
        return VoiceLang::Urdu;
    }
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| !c.is_alphanumeric());
        if matches!(
            clean,
            "است"
                | "هست"
                | "نیست"
                | "رو"
                | "تایمر"
                | "دقیقه"
                | "ساعت"
                | "پیلوین"
                | "چطور"
                | "چطوری"
                | "خوب"
                | "خوبی"
                | "برای"
                | "بذار"
                | "بگذار"
                | "شد"
                | "کردم"
                | "کن"
                | "ممنون"
                | "باشه"
                | "این"
                | "اون"
                | "چنده"
                | "شمسی"
                | "فارسی"
                | "تنظیم"
                | "برنامه"
                | "سیستم"
                | "رم"
        ) || clean.starts_with("می‌")
            || clean.starts_with("نمی‌")
        {
            persian_hits += 2;
        }
        if matches!(
            clean,
            "مرحبا"
                | "مرحباً"
                | "أهلا"
                | "أهلاً"
                | "كيف"
                | "حالك"
                | "شكرا"
                | "شكراً"
                | "اليوم"
                | "العربية"
                | "الوقت"
                | "ما"
                | "هذا"
                | "هذه"
                | "نعم"
                | "النظام"
                | "من"
                | "إلى"
        ) || clean.starts_with("ال") && clean.chars().count() >= 4
        {
            arabic_hits += 2;
        }
    }
    if persian_hits > arabic_hits {
        VoiceLang::Persian
    } else if arabic_hits > 0 {
        VoiceLang::Arabic
    } else {
        // Default Arabic-script fallback when ambiguous (e.g. standalone "سلام"): Persian
        VoiceLang::Persian
    }
}

pub(crate) fn detect_text_lang(text: &str) -> &'static str {
    let mut ar_script = 0usize;
    let mut other_alpha = 0usize;
    for c in text.chars() {
        if is_arabic_script_char(c) {
            ar_script += 1;
        } else if c.is_alphabetic() {
            other_alpha += 1;
        }
    }
    if ar_script > 0 && ar_script >= other_alpha / 2 {
        match classify_arabic_script(text) {
            VoiceLang::Persian => "fa",
            VoiceLang::Arabic => "ar",
            VoiceLang::Urdu => "ur",
        }
    } else {
        "en"
    }
}

pub fn is_persian(text: &str) -> bool {
    detect_text_lang(text) == "fa"
}

// ---------------------------------------------------------------- GapGPT Smart Brain (gapgpt-gemma-26b-a4b + Real-Time SSE Streaming)
fn system_prompt(client_ctx: &Value, full_access: bool) -> String {
    let vol = audio::volume()
        .map(|(v, m)| {
            format!(
                "{}%{}",
                (v * 100.0).round() as i32,
                if m { " (muted)" } else { "" }
            )
        })
        .unwrap_or_else(|| "unknown".into());
    let fg = hit::fg_context();
    let active_app = fg["title"].as_str().unwrap_or("");
    let skin = settings::get("skin")
        .as_str()
        .unwrap_or("glass")
        .to_string();
    let face = settings::get("face").as_str().unwrap_or("eyes").to_string();
    let cal = settings::get("calendar")
        .as_str()
        .unwrap_or("gregorian")
        .to_string();
    let shelf_names: Vec<String> = shelf::list()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["name"].as_str().map(str::to_string))
        .take(8)
        .collect();
    let notes_count = store::notes().as_array().map(|a| a.len()).unwrap_or(0);
    let local_time = client_ctx["time"].as_str().unwrap_or("");
    let local_date = client_ctx["date"].as_str().unwrap_or("");
    let media = client_ctx["media"].as_str().unwrap_or("");
    let timer = client_ctx["timer"].as_str().unwrap_or("idle");
    let net_state = client_ctx["net"].as_str().unwrap_or("online");
    let recent_notifs = client_ctx["notifs"].as_str().unwrap_or("none");
    let is_voice_turn = client_ctx["inputMode"].as_str() == Some("voice");
    let style_note = if is_voice_turn {
        "The user is SPEAKING by voice — reply warmly, expressively, and naturally as spoken conversation (1–3 crisp sentences unless asked for detail), with no markdown syntax, bullet symbols, raw URLs, or emojis."
    } else {
        "The user is CHATTING by text (text-only reply, will not be spoken) — keep replies clear and concise, using clean Markdown when helpful."
    };
    let access_note = if full_access {
        "To execute actions, invoke tool calls directly (via native tool_calls or <|tool_call>call:NAME{JSON}<tool_call|>). NEVER say you performed an action without invoking its tool first! Available tools:\n\
         - Island: switch_theme{\"theme\":\"glass|frost|black|aurora|nebula|crystal|solar|venom|cyber|sakura|emerald|prism\"}, set_timer{\"minutes\":5}, control_pillvyn_ui{\"action\":\"open|close|flash\",\"panel\":\"ai|settings|notes|clips|shelf|inbox|vault|tour|timer\",\"settings_tab\":\"appearance|ai|behavior|features|about\"}, manage_settings{\"action\":\"get|set\",\"key\":\"...\",\"value\":...}, save_note{\"text\":\"...\",\"remind_minutes\":0}, manage_notes{\"action\":\"pin|unpin|delete\",\"query\":\"...\"}, manage_shelf{\"action\":\"list|add|reveal|clear\",\"path\":\"...\"}, manage_notifications{\"action\":\"list|clear\"}, generate_password{\"length\":18,\"symbols\":true}, copy_to_clipboard{\"text\":\"...\"}, get_clipboard{}, take_screenshot{}, ocr_screen{}\n\
         - Media/Audio/Web: media_control{\"action\":\"toggle|next|prev\"}, set_volume{\"percent\":50,\"mute\":false}, set_brightness{\"percent\":70}, open_url{\"url\":\"...\"}, web_search{\"query\":\"...\"}\n\
         - Windows System: get_system_info{}, launch_app{\"target\":\"chrome|vscode|notepad|...\"}, manage_window{\"action\":\"list|focus|minimize|maximize|restore|close\",\"title_filter\":\"...\"}, list_processes{}, kill_process{\"target\":\"...\"}, file_list{\"path\":\"desktop\"}, file_read{\"path\":\"...\"}, file_write{\"path\":\"desktop/file.txt\",\"content\":\"...\"}, file_search{\"directory\":\"desktop\",\"query\":\"...\"}, run_powershell{\"command\":\"...\"}, keyboard_action{\"action\":\"type|shortcut\",\"text\":\"...\"}, power_control{\"action\":\"lock|sleep|display_off|empty_recycle_bin\"}"
    } else {
        "To execute actions, invoke tool calls directly (via native tool_calls or <|tool_call>call:NAME{JSON}<tool_call|>). Available tools: switch_theme, set_timer, control_pillvyn_ui, manage_settings, save_note, manage_notes, manage_shelf, manage_notifications, generate_password, copy_to_clipboard, get_clipboard, take_screenshot, ocr_screen, media_control, set_volume, open_url, web_search, get_system_info."
    };
    format!(
        "You are PILLVYN v4.2, a fast, deeply integrated, multilingual Dynamic Island AI voice & desktop assistant for Windows powered by GapGPT (Gemma 4 26B).\n\
         - Language: You natively support ALL world languages (Persian/فارسی, English, Arabic, Spanish, French, German, Turkish, Russian, Chinese, Japanese, Korean, Hindi, Urdu, etc.) plus natural mixed-language / code-switched speech. Always reply in the exact language or natural mix the user used. In Persian, write warm, fluent, natural everyday Persian.\n\
         - {style_note}\n\
         - {access_note}\n\
         - Shortcuts: Ctrl+Alt+A (AI voice), Ctrl+Alt+N (Quick Note), Ctrl+Alt+T (OCR). Return valid JSON if explicitly requested.\n\
         Live State: time={local_time}, date={local_date}, calendar={cal}, theme={skin}, face={face}, volume={vol}, playing=\"{media}\", timer={timer}, net={net_state}, shelf=[{}], notes={notes_count}, recent_notifs=\"{recent_notifs}\", active_window=\"{active_app}\".",
        shelf_names.join(", ")
    )
}

#[derive(Default, Clone)]
pub(crate) struct StreamToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Default)]
pub(crate) struct StreamAccum {
    pub content: String,
    pub tool_calls: Vec<StreamToolCall>,
    pub model: String,
    pub used_inline_tools: bool,
    pub raw_inline_calls: String,
}

fn strip_tag_pair(input: &str, open: &str, closes: &[&str]) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let after = &rest[start + open.len()..];
        let end_hit = closes
            .iter()
            .filter_map(|cl| after.find(cl).map(|pos| pos + cl.len()))
            .min();
        if let Some(skip) = end_hit {
            rest = &after[skip..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn strip_gemma_control_tokens(text: &str) -> String {
    let s1 = strip_tag_pair(text, "<|tool_call>", &["<tool_call|>", "<|/tool_call>"]);
    let s2 = strip_tag_pair(&s1, "<|channel>", &["<channel|>", "<|/channel>"]);
    // Suppress an incomplete trailing `<|tool` or `<|channel` prefix during live SSE streaming
    if let Some(partial) = s2.rfind("<|tool").or_else(|| s2.rfind("<|channel")) {
        s2[..partial].to_string()
    } else {
        s2
    }
}

/// Converts Gemma 4 inline argument syntax (`{theme: "prism", minutes: 5}` or `{path: <|"foo"|>}`)
/// into strict JSON (`{"theme": "prism", "minutes": 5}`).
fn gemma_obj_to_json(raw: &str) -> String {
    let normalized = raw.replace("<|\"", "\"").replace("\"|>", "\"");
    let chars: Vec<char> = normalized.chars().collect();
    let mut out = String::with_capacity(normalized.len() + 16);
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut expect_key = false;

    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            expect_key = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '{' || c == ',' {
            expect_key = true;
            out.push(c);
            i += 1;
            continue;
        }
        if expect_key && (c.is_ascii_alphabetic() || c == '_') {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-')
            {
                i += 1;
            }
            let mut look = i;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            if look < chars.len() && chars[look] == ':' {
                out.push('"');
                out.push_str(&ident);
                out.push('"');
            } else {
                out.push_str(&ident);
            }
            expect_key = false;
            continue;
        }
        if !c.is_whitespace() {
            expect_key = false;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Bulletproof fallback parser: if GapGPT's upstream Gemma 4 proxy leaks raw
/// `<|tool_call>call:[ns:]name{...}<tool_call|>` blocks into `content` instead of
/// structured OpenAI `tool_calls`, extract, normalize, and promote them into real `tool_calls`.
pub(crate) fn extract_inline_gemma_tool_calls(acc: &mut StreamAccum) {
    if !acc.content.contains("<|tool_call>") {
        if acc.content.contains("<|channel>") {
            acc.content = strip_gemma_control_tokens(&acc.content).trim().to_string();
        }
        return;
    }
    let src = acc.content.clone();
    let mut rest = src.as_str();
    let mut idx = acc.tool_calls.len();
    let before_count = idx;
    while let Some(start) = rest.find("<|tool_call>") {
        let after = &rest[start + "<|tool_call>".len()..];
        let (block, next_rest) = if let Some(end) = after.find("<tool_call|>") {
            (&after[..end], &after[end + "<tool_call|>".len()..])
        } else if let Some(end) = after.find("<|/tool_call>") {
            (&after[..end], &after[end + "<|/tool_call>".len()..])
        } else {
            (after, "")
        };
        rest = next_rest;

        let trimmed = block.trim();
        let body = trimmed.strip_prefix("call:").unwrap_or(trimmed).trim();
        let Some(brace) = body.find('{') else {
            continue;
        };
        let raw_name = body[..brace].trim();
        let base_name = raw_name.rsplit(':').next().unwrap_or(raw_name).trim();
        let raw_args = body[brace..].trim();
        let json_str = gemma_obj_to_json(raw_args);
        let mut args_val: Value = serde_json::from_str(&json_str).unwrap_or_else(|_| json!({}));

        let mut mapped_name = match base_name {
            "write_file" => "file_write",
            "read_file" => "file_read",
            "list_files" | "list_dir" => "file_list",
            "search_files" => "file_search",
            "open_app" | "start_app" => "launch_app",
            "run_shell" | "powershell" => "run_powershell",
            "set_theme" | "change_theme" => "switch_theme",
            "start_timer" => "set_timer",
            other => other,
        }
        .to_string();

        if let Some(obj) = args_val.as_object_mut() {
            if matches!(
                mapped_name.as_str(),
                "file_write" | "file_read" | "file_list"
            ) && !obj.contains_key("path")
            {
                if let Some(fp) = obj.remove("file_path").or_else(|| obj.remove("filepath")) {
                    obj.insert("path".into(), fp);
                }
            }
            if mapped_name == "control_pillvyn_ui"
                && obj.get("panel").and_then(|v| v.as_str()) == Some("timer")
                && (obj.contains_key("duration_minutes") || obj.contains_key("minutes"))
            {
                let mins = obj
                    .get("minutes")
                    .or_else(|| obj.get("duration_minutes"))
                    .cloned()
                    .unwrap_or_else(|| json!(5));
                mapped_name = "set_timer".into();
                *obj = serde_json::Map::new();
                obj.insert("minutes".into(), mins);
            }
            if mapped_name == "set_timer" && !obj.contains_key("minutes") {
                if let Some(dm) = obj.remove("duration_minutes") {
                    obj.insert("minutes".into(), dm);
                } else if let Some(ds) = obj.remove("duration_seconds").and_then(|v| v.as_f64()) {
                    obj.insert("minutes".into(), json!((ds / 60.0).max(0.5)));
                }
            }
        }

        idx += 1;
        acc.tool_calls.push(StreamToolCall {
            id: format!("call_gemma_{idx}"),
            name: mapped_name,
            arguments: args_val.to_string(),
        });
    }
    if idx > before_count {
        acc.used_inline_tools = true;
        acc.raw_inline_calls = src.clone();
    }
    acc.content = strip_gemma_control_tokens(&src).trim().to_string();
}

pub(crate) fn apply_sse_data(acc: &mut StreamAccum, data: &str) -> Option<String> {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    if let Some(m) = v["model"].as_str() {
        if !m.is_empty() {
            acc.model = m.to_string();
        }
    }
    let delta = &v["choices"][0]["delta"];
    let mut text_delta = None;
    if let Some(c) = delta["content"].as_str() {
        if !c.is_empty() {
            acc.content.push_str(c);
            text_delta = Some(c.to_string());
        }
    }
    if let Some(tcs) = delta["tool_calls"].as_array() {
        for tc in tcs {
            let idx = tc["index"].as_u64().unwrap_or(0) as usize;
            while acc.tool_calls.len() <= idx {
                acc.tool_calls.push(StreamToolCall::default());
            }
            let slot = &mut acc.tool_calls[idx];
            if let Some(id) = tc["id"].as_str().filter(|s| !s.is_empty()) {
                slot.id = id.to_string();
            }
            if let Some(name) = tc["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                slot.name.push_str(name);
            }
            if let Some(args) = tc["function"]["arguments"].as_str() {
                slot.arguments.push_str(args);
            }
        }
    }
    text_delta
}

fn call_gapgpt_nonstream(
    api_key: &str,
    model: &str,
    messages: &[Value],
    full_access: bool,
    deep_reasoning: bool,
) -> Result<StreamAccum, String> {
    let auth = format!("Bearer {api_key}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Content-Type", "application/json"),
    ];
    let tools = ai_tools::tool_definitions(full_access);
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "tools": tools,
        "tool_choice": "auto",
        "stream": false,
        "temperature": 0.3,
    });
    if !deep_reasoning {
        payload["reasoning_effort"] = json!("none");
    }
    let body = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let (status, resp) = net_http::request("POST", GAPGPT_CHAT_URL, &headers, Some(&body), 45_000)?;
    if !(200..300).contains(&status) {
        let txt = String::from_utf8_lossy(&resp);
        return Err(format!(
            "GapGPT HTTP {status}: {}",
            txt.chars().take(180).collect::<String>()
        ));
    }
    let parsed: Value = serde_json::from_slice(&resp).map_err(|e| format!("Invalid JSON: {e}"))?;
    let mut acc = StreamAccum {
        model: parsed["model"].as_str().unwrap_or(model).to_string(),
        ..Default::default()
    };
    let msg = &parsed["choices"][0]["message"];
    if let Some(c) = msg["content"].as_str() {
        acc.content = c.to_string();
    }
    if let Some(tcs) = msg["tool_calls"].as_array() {
        for tc in tcs {
            acc.tool_calls.push(StreamToolCall {
                id: tc["id"].as_str().unwrap_or("").to_string(),
                name: tc["function"]["name"].as_str().unwrap_or("").to_string(),
                arguments: tc["function"]["arguments"]
                    .as_str()
                    .unwrap_or("{}")
                    .to_string(),
            });
        }
    }
    Ok(acc)
}

fn call_gapgpt_stream(
    api_key: &str,
    model: &str,
    messages: &[Value],
    full_access: bool,
    deep_reasoning: bool,
    round: usize,
    my_gen: u64,
) -> Result<StreamAccum, String> {
    let auth = format!("Bearer {api_key}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Content-Type", "application/json"),
        ("Accept", "text/event-stream"),
    ];
    let tools = ai_tools::tool_definitions(full_access);
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "tools": tools,
        "tool_choice": "auto",
        "stream": true,
        "temperature": 0.3,
    });
    if !deep_reasoning {
        payload["reasoning_effort"] = json!("none");
    }
    let body = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;

    let mut last_err = String::new();
    for attempt in 0..3 {
        if CHAT_CANCEL.load(SeqCst) || CHAT_GEN.load(SeqCst) != my_gen {
            return Err("cancelled".into());
        }
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(650 * attempt as u64));
        }
        let mut acc = StreamAccum {
            model: model.to_string(),
            ..Default::default()
        };
        let mut saw_sse = false;
        let res = net_http::post_sse(
            GAPGPT_CHAT_URL,
            &headers,
            &body,
            45_000,
            Some(&CHAT_CANCEL),
            |line| {
                if CHAT_GEN.load(SeqCst) != my_gen {
                    return;
                }
                if let Some(data) = line.strip_prefix("data:") {
                    saw_sse = true;
                    if let Some(delta) = apply_sse_data(&mut acc, data) {
                        // Never leak raw Gemma 4 `<|tool_call>` or `<|channel>` control markup into the live UI or voice stream
                        if !acc.content.contains("<|tool") && !acc.content.contains("<|channel") {
                            sys::emit(
                                "ai-stream",
                                json!({ "delta": delta, "text": acc.content, "round": round, "gen": my_gen }),
                            );
                        }
                    }
                }
            },
        );

        match res {
            Ok((status, _))
                if (200..300).contains(&status)
                    && (saw_sse || !acc.content.is_empty() || !acc.tool_calls.is_empty()) =>
            {
                extract_inline_gemma_tool_calls(&mut acc);
                return Ok(acc);
            }
            Ok((status, _)) if (200..300).contains(&status) => {
                // Edge case: proxy buffered SSE and closed empty; fall back cleanly to non-stream JSON
                if let Ok(mut fallback) =
                    call_gapgpt_nonstream(api_key, model, messages, full_access, deep_reasoning)
                {
                    extract_inline_gemma_tool_calls(&mut fallback);
                    if !fallback.content.is_empty() {
                        sys::emit(
                            "ai-stream",
                            json!({ "delta": fallback.content, "text": fallback.content, "round": round, "gen": my_gen }),
                        );
                    }
                    return Ok(fallback);
                }
                last_err = "GapGPT returned an empty stream".into();
            }
            Ok((status, err_bytes)) => {
                let txt = String::from_utf8_lossy(&err_bytes);
                let parsed_msg = serde_json::from_slice::<Value>(&err_bytes)
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                    .unwrap_or_else(|| txt.chars().take(180).collect());
                last_err = format!("GapGPT HTTP {status}: {parsed_msg}");
                if matches!(status, 429 | 502 | 503 | 504) {
                    continue;
                }
                return Err(last_err);
            }
            Err(e) if e == "cancelled" => return Err(e),
            Err(e) => {
                last_err = format!("GapGPT connection error: {e}");
            }
        }
    }
    Err(last_err)
}

/// Keeps `HISTORY` bounded without ever leaving an orphan `tool` message at index 0.
pub(crate) fn trim_history(h: &mut Vec<Value>, max_len: usize) {
    while h.len() > max_len {
        h.remove(0);
    }
    while h.first().and_then(|m| m["role"].as_str()) == Some("tool") {
        h.remove(0);
    }
}

pub fn clear_history() {
    cancel_chat();
    HISTORY.lock().unwrap().clear();
}

pub fn chat(user_text: &str, client_ctx: Value) -> Value {
    let text = user_text.trim();
    if text.is_empty() {
        return json!({ "ok": false, "error": "empty message" });
    }
    let Some(api_key) = load_api_key() else {
        return json!({
            "ok": false,
            "error": "No GapGPT API key configured. Check Settings → AI."
        });
    };

    // Start a new turn generation and clear cancellation flag
    let my_gen = CHAT_GEN.fetch_add(1, SeqCst) + 1;
    CHAT_CANCEL.store(false, SeqCst);

    let model = settings::get("aiModel")
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_MODEL)
        .to_string();
    let full_access = settings::get("aiFullAccess") != Value::Bool(false);
    let deep_reasoning = settings::get("aiReasoning").as_str() == Some("deep");

    // Snapshot history transactionally — NEVER mutate global HISTORY until this turn finishes cleanly!
    let mut conv = {
        let h = HISTORY.lock().unwrap();
        let mut msgs = Vec::with_capacity(h.len() + 2);
        msgs.push(json!({ "role": "system", "content": system_prompt(&client_ctx, full_access) }));
        msgs.extend(h.iter().cloned());
        msgs
    };
    let user_msg = json!({ "role": "user", "content": text });
    conv.push(user_msg.clone());
    let mut turn_msgs: Vec<Value> = vec![user_msg];

    let mut tool_badges: Vec<String> = Vec::new();
    let mut final_reply = String::new();
    let mut used_model = model.clone();
    let t0 = Instant::now();

    for round in 0..6 {
        if CHAT_CANCEL.load(SeqCst) || CHAT_GEN.load(SeqCst) != my_gen {
            return json!({ "ok": false, "cancelled": true, "error": "Stopped" });
        }
        let streamed = match call_gapgpt_stream(
            &api_key,
            &model,
            &conv,
            full_access,
            deep_reasoning,
            round,
            my_gen,
        ) {
            Ok(s) => s,
            Err(e) if e == "cancelled" => {
                return json!({ "ok": false, "cancelled": true, "error": "Stopped" });
            }
            Err(e) => {
                return json!({ "ok": false, "error": e });
            }
        };
        if CHAT_CANCEL.load(SeqCst) || CHAT_GEN.load(SeqCst) != my_gen {
            return json!({ "ok": false, "cancelled": true, "error": "Stopped" });
        }
        if !streamed.model.is_empty() {
            used_model = streamed.model;
        }

        let valid_calls: Vec<StreamToolCall> = streamed
            .tool_calls
            .into_iter()
            .filter(|tc| !tc.name.is_empty())
            .collect();

        if !valid_calls.is_empty() {
            let inline_mode = streamed.used_inline_tools;
            let tcalls_json: Vec<Value> = valid_calls
                .iter()
                .enumerate()
                .map(|(i, tc)| {
                    let id = if tc.id.is_empty() {
                        format!("call_{round}_{i}")
                    } else {
                        tc.id.clone()
                    };
                    json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": if tc.arguments.is_empty() { "{}".to_string() } else { tc.arguments.clone() },
                        }
                    })
                })
                .collect();

            if !inline_mode {
                let assistant_msg = json!({
                    "role": "assistant",
                    "content": if streamed.content.is_empty() { Value::Null } else { Value::String(streamed.content) },
                    "tool_calls": tcalls_json,
                });
                conv.push(assistant_msg.clone());
                turn_msgs.push(assistant_msg);
            } else {
                conv.push(json!({ "role": "assistant", "content": streamed.raw_inline_calls }));
            }

            let mut inline_results: Vec<String> = Vec::new();
            for tc in &tcalls_json {
                if CHAT_CANCEL.load(SeqCst) || CHAT_GEN.load(SeqCst) != my_gen {
                    return json!({ "ok": false, "cancelled": true, "error": "Stopped" });
                }
                let id = tc["id"].as_str().unwrap_or("call_0");
                let fname = tc["function"]["name"].as_str().unwrap_or("");
                let raw_args = tc["function"]["arguments"].as_str().unwrap_or("{}");
                let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                sys::emit("ai-tool", json!({ "name": fname, "status": "running" }));
                let (result_json, badge) = ai_tools::execute_tool(fname, &args, full_access);
                tool_badges.push(badge.clone());
                sys::emit(
                    "ai-tool",
                    json!({ "name": fname, "badge": badge, "status": "done" }),
                );
                if inline_mode {
                    inline_results.push(format!("- {fname} => {result_json}"));
                } else {
                    let tool_msg = json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": result_json,
                    });
                    conv.push(tool_msg.clone());
                    turn_msgs.push(tool_msg);
                }
            }
            if inline_mode {
                conv.push(json!({
                    "role": "user",
                    "content": format!(
                        "[Tool execution completed]\n{}\nReply directly to the user confirming these completed results in their language. Do not repeat these tool calls.",
                        inline_results.join("\n")
                    ),
                }));
            }
            continue;
        }

        final_reply = streamed.content.trim().to_string();
        if final_reply.is_empty() && !tool_badges.is_empty() {
            final_reply = if is_persian(text) {
                format!("انجام شد: {}", tool_badges.join(" · "))
            } else {
                format!("Done: {}", tool_badges.join(" · "))
            };
        }
        turn_msgs.push(json!({ "role": "assistant", "content": final_reply }));
        // Commit the entire turn atomically only if still the active generation
        if !CHAT_CANCEL.load(SeqCst) && CHAT_GEN.load(SeqCst) == my_gen {
            let mut h = HISTORY.lock().unwrap();
            h.extend(turn_msgs);
            trim_history(&mut h, MAX_HISTORY);
        }
        break;
    }

    let lang = detect_text_lang(&final_reply);
    json!({
        "ok": true,
        "reply": final_reply,
        "lang": lang,
        "tools": tool_badges,
        "model": used_model,
        "ms": t0.elapsed().as_millis() as u64,
    })
}

// ---------------------------------------------------------------- All-Language & Mixed-Language Broadcast-Clean Edge Neural TTS
/// Strips markdown, code blocks, URLs, emojis, and expands technical symbols into natural spoken
/// phrasing so Microsoft Edge Neural TTS delivers crisp, natural speech in any language.
pub(crate) fn clean_for_tts(raw: &str) -> String {
    let mut s = raw.to_string();
    // Remove fenced code blocks (keep conversational prose only)
    while let Some(a) = s.find("```") {
        let rest = &s[a + 3..];
        if let Some(b) = rest.find("```") {
            s.replace_range(a..a + 3 + b + 3, " ");
        } else {
            s.truncate(a);
            break;
        }
    }
    // Convert markdown links [label](url) -> label
    while let Some(open) = s.find('[') {
        let rest = &s[open + 1..];
        let Some(mid) = rest.find("](") else { break };
        let after = &rest[mid + 2..];
        let Some(close) = after.find(')') else { break };
        let label = rest[..mid].to_string();
        s.replace_range(open..open + 1 + mid + 2 + close + 1, &label);
    }
    let persian = is_persian(&s);
    if persian {
        s = s
            .replace("°C", " درجه ")
            .replace("GB", " گیگابایت ")
            .replace("MB", " مگابایت ")
            .replace("CPU", " سی‌پی‌یو ")
            .replace("RAM", " رم ")
            .replace(['%', '٪'], " درصد ")
            .replace('→', " به ");
    }
    // Drop bare http(s) URLs and markdown punctuation + emojis/symbols
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if word.starts_with("http://") || word.starts_with("https://") {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            let u = c as u32;
            let is_emoji = (0x1F000..=0x1FAFF).contains(&u)
                || (0x2300..=0x23FF).contains(&u)
                || (0x2600..=0x27BF).contains(&u)
                || (0x2B00..=0x2BFF).contains(&u)
                || (0xFE00..=0xFE0F).contains(&u)
                || u == 0x200D;
            if is_emoji || matches!(c, '*' | '`' | '#' | '_' | '~' | '>' | '|' | '•' | '▪' | '◦')
            {
                continue;
            }
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits mixed-script text (e.g. Persian + English/Latin/CJK/Cyrillic in the same sentence)
/// into clean contiguous `(voice_name, text)` runs so monolingual Persian/Arabic/Urdu voices
/// never mangle embedded English or foreign words, while Multilingual Neural handles 45+ languages seamlessly.
pub(crate) fn split_multilingual_runs(
    clean: &str,
    fa_voice: &str,
    multi_voice: &str,
) -> Vec<(String, String)> {
    const AR_VOICE: &str = "ar-SA-ZariyahNeural";
    const UR_VOICE: &str = "ur-PK-UzmaNeural";

    let ar_kind = classify_arabic_script(clean);
    let ar_voice = match ar_kind {
        VoiceLang::Arabic => AR_VOICE,
        VoiceLang::Urdu => UR_VOICE,
        _ => fa_voice,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TokenKind {
        ArabicScript,
        OtherScript,
        Neutral,
    }

    let classify_word = |w: &str| -> TokenKind {
        let mut ar = 0usize;
        let mut other = 0usize;
        for c in w.chars() {
            if is_arabic_script_char(c) {
                ar += 1;
            } else if c.is_alphabetic() {
                other += 1;
            }
        }
        if ar > 0 && ar >= other {
            TokenKind::ArabicScript
        } else if other > 0 {
            TokenKind::OtherScript
        } else {
            TokenKind::Neutral
        }
    };

    let words: Vec<&str> = clean.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let kinds: Vec<TokenKind> = words.iter().map(|w| classify_word(w)).collect();

    // Fast path: purely one script family -> 1 single run, zero splitting!
    let has_ar = kinds.contains(&TokenKind::ArabicScript);
    let has_other = kinds.contains(&TokenKind::OtherScript);
    if !has_ar {
        return vec![(multi_voice.to_string(), clean.to_string())];
    }
    if !has_other {
        return vec![(ar_voice.to_string(), clean.to_string())];
    }

    // Resolve neutral tokens (numbers, punctuation) to their nearest neighbor script so "5 دقیقه" or "Windows 11" stay intact
    let mut resolved = Vec::with_capacity(words.len());
    for i in 0..words.len() {
        if kinds[i] != TokenKind::Neutral {
            resolved.push(kinds[i]);
        } else {
            let next = kinds[i + 1..]
                .iter()
                .find(|&&k| k != TokenKind::Neutral)
                .copied();
            let prev = resolved
                .iter()
                .rev()
                .find(|&&k| k != TokenKind::Neutral)
                .copied();
            resolved.push(next.or(prev).unwrap_or(TokenKind::ArabicScript));
        }
    }

    let mut runs: Vec<(String, String)> = Vec::new();
    let mut cur_kind = resolved[0];
    let mut buf: Vec<&str> = Vec::new();
    for (w, k) in words.into_iter().zip(resolved) {
        if k != cur_kind && !buf.is_empty() {
            let v = if cur_kind == TokenKind::ArabicScript {
                ar_voice
            } else {
                multi_voice
            };
            runs.push((v.to_string(), buf.join(" ")));
            buf.clear();
            cur_kind = k;
        }
        buf.push(w);
    }
    if !buf.is_empty() {
        let v = if cur_kind == TokenKind::ArabicScript {
            ar_voice
        } else {
            multi_voice
        };
        runs.push((v.to_string(), buf.join(" ")));
    }
    // Cap run fragmentation for ultra-long technical text (keep <= 8 parallel segments)
    if runs.len() > 8 {
        let primary = if ar_kind == VoiceLang::Arabic {
            multi_voice
        } else if is_persian(clean) {
            ar_voice
        } else {
            multi_voice
        };
        return vec![(primary.to_string(), clean.to_string())];
    }
    runs
}

/// Strips any leading ID3v2 header from an MP3 buffer so consecutive 24kHz 48kbps MPEG frames
/// stitch together seamlessly with zero clicks or pauses.
pub(crate) fn strip_mp3_id3v2(mp3: &[u8]) -> &[u8] {
    if mp3.len() >= 10 && &mp3[0..3] == b"ID3" {
        let size = ((mp3[6] as usize & 0x7F) << 21)
            | ((mp3[7] as usize & 0x7F) << 14)
            | ((mp3[8] as usize & 0x7F) << 7)
            | (mp3[9] as usize & 0x7F);
        let skip = 10 + size;
        if skip < mp3.len() {
            return &mp3[skip..];
        }
    }
    mp3
}

fn format_signed_pct(n: i64) -> String {
    if n >= 0 {
        format!("+{n}%")
    } else {
        format!("{n}%")
    }
}

pub fn synthesize_tts(
    text: &str,
    voice_override: Option<&str>,
    rate_override: Option<i64>,
    volume_override: Option<i64>,
) -> Value {
    let clean = clean_for_tts(text);
    if clean.is_empty() {
        return json!({ "ok": false, "error": "empty text after sanitizing" });
    }
    let fa_voice = settings::get("aiTtsVoiceFa")
        .as_str()
        .unwrap_or("fa-IR-DilaraNeural")
        .to_string();
    let multi_voice = settings::get("aiTtsVoiceEn")
        .as_str()
        .unwrap_or("en-US-AvaMultilingualNeural")
        .to_string();
    let rate_num = rate_override
        .unwrap_or_else(|| settings::get("aiTtsRate").as_i64().unwrap_or(8))
        .clamp(-50, 100);
    let vol_pct = volume_override
        .unwrap_or_else(|| settings::get("aiTtsVolume").as_i64().unwrap_or(90))
        .clamp(0, 100);
    let ssml_vol = format_signed_pct((vol_pct - 100).clamp(-50, 0));
    let ssml_rate = format_signed_pct(rate_num);

    let runs: Vec<(String, String)> = match voice_override.filter(|v| !v.is_empty() && *v != "auto")
    {
        Some(v) => vec![(v.to_string(), clean)],
        None => split_multilingual_runs(&clean, &fa_voice, &multi_voice),
    };
    if runs.is_empty() {
        return json!({ "ok": false, "error": "empty TTS runs" });
    }

    if runs.len() == 1 {
        let (ref voice, ref seg) = runs[0];
        return match net_http::edge_tts_mp3(seg, voice, &ssml_rate, &ssml_vol) {
            Ok(mp3) => json!({
                "ok": true,
                "audioB64": sys::b64(&mp3),
                "mime": "audio/mpeg",
                "voice": voice,
                "voices": [voice],
                "segments": 1,
                "bytes": mp3.len(),
            }),
            Err(e) => json!({ "ok": false, "error": e }),
        };
    }

    // Parallel mixed-language synthesis: all runs execute concurrently over Edge Neural TTS
    // and stitch cleanly into one gapless 24kHz mono MP3 stream!
    let results: Vec<Result<Vec<u8>, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = runs
            .iter()
            .map(|(voice, seg)| {
                let rate_ref = ssml_rate.as_str();
                let vol_ref = ssml_vol.as_str();
                s.spawn(move || {
                    net_http::edge_tts_mp3(seg, voice, rate_ref, vol_ref)
                        .or_else(|_| net_http::edge_tts_mp3(seg, voice, rate_ref, vol_ref))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("TTS worker panicked".into()))
            })
            .collect()
    });

    let mut stitched = Vec::with_capacity(32_768);
    let mut used_voices: Vec<String> = Vec::new();
    let mut first_err: Option<String> = None;
    for (idx, res) in results.into_iter().enumerate() {
        match res {
            Ok(mp3) => {
                let slice = if stitched.is_empty() {
                    mp3.as_slice()
                } else {
                    strip_mp3_id3v2(&mp3)
                };
                stitched.extend_from_slice(slice);
                if !used_voices.contains(&runs[idx].0) {
                    used_voices.push(runs[idx].0.clone());
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if stitched.is_empty() {
        return json!({ "ok": false, "error": first_err.unwrap_or_else(|| "TTS failed".into()) });
    }
    json!({
        "ok": true,
        "audioB64": sys::b64(&stitched),
        "mime": "audio/mpeg",
        "voice": used_voices.join(" + "),
        "voices": used_voices,
        "segments": runs.len(),
        "bytes": stitched.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_gapgpt_key_decodes_cleanly() {
        let k = default_api_key();
        assert!(k.starts_with("sk-"));
        assert!(k.len() >= 48);
    }

    #[test]
    fn wake_word_matches_english_persian_and_fuzzy_whisper_variants() {
        assert_eq!(match_wake_word("Hello PILLVYN"), Some(String::new()));
        assert_eq!(
            match_wake_word("Hello PILLVYN, open https://github.com"),
            Some("open https://github.com".into())
        );
        assert_eq!(
            match_wake_word("Hello pill win, set a 5 minute timer"),
            Some("set a 5 minute timer".into())
        );
        assert_eq!(
            match_wake_word("HELLO P I L L V W ION OPEN CHROME"),
            Some("OPEN CHROME".into())
        );
        assert_eq!(
            match_wake_word("Hey Pilven what time is it?"),
            Some("what time is it?".into())
        );
        assert_eq!(match_wake_word("سلام پیلوین"), Some(String::new()));
        assert_eq!(
            match_wake_word("سلام پیل وین! تایمر رو روی ۵ دقیقه بذار"),
            Some("تایمر رو روی ۵ دقیقه بذار".into())
        );
        assert_eq!(
            match_wake_word("پیلوین کروم رو باز کن"),
            Some("کروم رو باز کن".into())
        );
        assert_eq!(match_wake_word("just a normal English sentence"), None);
        assert_eq!(match_wake_word("سلام چطوری رفیق"), None);
    }

    #[test]
    fn sse_parser_accumulates_text_and_parallel_tool_calls() {
        let mut acc = StreamAccum::default();
        assert_eq!(
            apply_sse_data(
                &mut acc,
                r#"{"model":"google/gemma-4-26B-A4B-it","choices":[{"index":0,"delta":{"content":"سلام "}}]}"#,
            ),
            Some("سلام ".into())
        );
        assert_eq!(
            apply_sse_data(
                &mut acc,
                r#"{"choices":[{"index":0,"delta":{"content":"پیلوین!"}}]}"#,
            ),
            Some("پیلوین!".into())
        );
        assert_eq!(acc.content, "سلام پیلوین!");
        assert_eq!(acc.model, "google/gemma-4-26B-A4B-it");

        let mut acc2 = StreamAccum::default();
        apply_sse_data(
            &mut acc2,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"id":"c0","index":0,"function":{"name":"set_timer"}}]}}]}"#,
        );
        apply_sse_data(
            &mut acc2,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"minutes\":5}"}}]}}]}"#,
        );
        apply_sse_data(
            &mut acc2,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"id":"c1","index":1,"function":{"name":"launch_app","arguments":"{\"target\":\"chrome\"}"}}]}}]}"#,
        );
        assert_eq!(acc2.tool_calls.len(), 2);
        assert_eq!(acc2.tool_calls[0].name, "set_timer");
        assert_eq!(acc2.tool_calls[0].arguments, r#"{"minutes":5}"#);
        assert_eq!(acc2.tool_calls[1].name, "launch_app");
    }

    #[test]
    fn detects_persian_vs_english_script() {
        assert!(is_persian("سلام چطوری؟"));
        assert!(is_persian("تایمر ۵ دقیقه تنظیم شد"));
        assert!(!is_persian("Timer set for 5 minutes."));
        assert!(!is_persian("Hello PILLVYN"));
    }

    #[test]
    fn sanitizes_markdown_and_emojis_for_tts() {
        let clean = clean_for_tts(
            "**سلام!** رم ۵۰% پر است (8 GB) ⏱️😊 [لینک](https://example.com) ```js\ncode\n```",
        );
        assert_eq!(clean, "سلام! رم ۵۰ درصد پر است (8 گیگابایت ) لینک");
    }

    #[test]
    fn builds_valid_whisper_multipart_payload() {
        let body = build_whisper_multipart("BOUND", b"RIFF1234", "fa", "");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--BOUND\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\nfa"));
        assert!(text.contains("filename=\"speech.wav\""));
        assert!(text.contains("RIFF1234"));
        assert!(text.ends_with("--BOUND--\r\n"));
    }

    #[test]
    fn trims_history_without_orphan_tool_messages() {
        let mut h = vec![
            json!({ "role": "user", "content": "hi" }),
            json!({ "role": "assistant", "tool_calls": [{"id":"1"}] }),
            json!({ "role": "tool", "tool_call_id": "1", "content": "{}" }),
            json!({ "role": "assistant", "content": "done" }),
            json!({ "role": "user", "content": "next" }),
        ];
        trim_history(&mut h, 3);
        assert_eq!(h[0]["role"].as_str(), Some("assistant"));
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn wake_word_supports_global_languages() {
        assert_eq!(
            match_wake_word("Hola PILLVYN, abre el navegador"),
            Some("abre el navegador".into())
        );
        assert_eq!(
            match_wake_word("Bonjour PILLVYN quelle heure est-il"),
            Some("quelle heure est-il".into())
        );
        assert_eq!(
            match_wake_word("Hallo PILLVYN starte Timer"),
            Some("starte Timer".into())
        );
        assert_eq!(
            match_wake_word("Merhaba PILLVYN saat kaç"),
            Some("saat kaç".into())
        );
        assert_eq!(
            match_wake_word("Привет Пилвин открой браузер"),
            Some("открой браузер".into())
        );
        assert_eq!(
            match_wake_word("مرحبا بيلفين كم الساعة"),
            Some("كم الساعة".into())
        );
        assert_eq!(
            match_wake_word("HELLO P I L L V Y AN SET A FIVE MINUTE TIMER"),
            Some("SET A FIVE MINUTE TIMER".into())
        );
        assert_eq!(
            match_wake_word("اولا پیلوین، ابر الرلخ"),
            Some("ابر الرلخ".into())
        );
    }

    #[test]
    fn splits_mixed_language_and_classifies_persian_arabic_urdu_multilingual() {
        assert_eq!(
            classify_arabic_script("سلام پیلوین! تایمر ۵ دقیقه تنظیم شد"),
            VoiceLang::Persian
        );
        assert_eq!(
            classify_arabic_script("مرحباً كيف حالك اليوم؟"),
            VoiceLang::Arabic
        );
        assert_eq!(classify_arabic_script("سلام آپ کیسے ہیں؟"), VoiceLang::Urdu);
        assert_eq!(detect_text_lang("Bonjour tout le monde!"), "en");
        assert_eq!(detect_text_lang("مرحباً بك في اليوم"), "ar");

        // Mixed Persian + English sentence splits seamlessly into native runs
        let runs = split_multilingual_runs(
            "سلام! برنامه Visual Studio Code و فایل settings.json باز شد",
            "fa-IR-DilaraNeural",
            "en-US-AvaMultilingualNeural",
        );
        assert_eq!(runs.len(), 5);
        assert_eq!(runs[0].0, "fa-IR-DilaraNeural");
        assert_eq!(runs[0].1, "سلام! برنامه");
        assert_eq!(runs[1].0, "en-US-AvaMultilingualNeural");
        assert_eq!(runs[1].1, "Visual Studio Code");
        assert_eq!(runs[2].0, "fa-IR-DilaraNeural");
        assert_eq!(runs[2].1, "و فایل");
        assert_eq!(runs[3].0, "en-US-AvaMultilingualNeural");
        assert_eq!(runs[3].1, "settings.json");
        assert_eq!(runs[4].0, "fa-IR-DilaraNeural");
        assert_eq!(runs[4].1, "باز شد");

        // Pure Spanish / Japanese stay single multilingual run
        let es = split_multilingual_runs(
            "Hola, el temporizador está listo.",
            "fa-IR-DilaraNeural",
            "en-US-AvaMultilingualNeural",
        );
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].0, "en-US-AvaMultilingualNeural");

        // ID3v2 strip helper cleanly skips 10 + 4 byte tag header
        let fake_mp3 = [
            b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4, 0xFF, 0xFB,
        ];
        assert_eq!(strip_mp3_id3v2(&fake_mp3), &[0xFF, 0xFB]);
    }

    #[test]
    fn recovers_leaked_gemma4_inline_tool_calls() {
        let mut acc = StreamAccum {
            content: r#"<|tool_call>call:pillvyn_system_control:switch_theme{theme: "prism"}<tool_call|><|tool_call>call:pillvyn_system_control:control_pillvyn_ui{panel: "timer", action: "start", duration_minutes: 5}<tool_call|><|tool_call>call:windows_system_control:write_file{file_path: "C:\\Users\\User\\Desktop\\pillvyn_v42_test.txt", content: "PILLVYN v4.2 Ready"}<tool_call|>"#.into(),
            ..Default::default()
        };
        extract_inline_gemma_tool_calls(&mut acc);
        assert!(acc.content.is_empty());
        assert_eq!(acc.tool_calls.len(), 3);
        assert_eq!(acc.tool_calls[0].name, "switch_theme");
        let a0: Value = serde_json::from_str(&acc.tool_calls[0].arguments).unwrap();
        assert_eq!(a0["theme"], "prism");
        assert_eq!(acc.tool_calls[1].name, "set_timer");
        let a1: Value = serde_json::from_str(&acc.tool_calls[1].arguments).unwrap();
        assert_eq!(a1["minutes"], 5);
        assert_eq!(acc.tool_calls[2].name, "file_write");
        let a2: Value = serde_json::from_str(&acc.tool_calls[2].arguments).unwrap();
        assert_eq!(a2["path"], r"C:\Users\User\Desktop\pillvyn_v42_test.txt");
        assert_eq!(a2["content"], "PILLVYN v4.2 Ready");
        assert!(acc.used_inline_tools);
        assert_eq!(
            strip_gemma_control_tokens("انجام شد!<|channel>thought\nhidden<channel|>"),
            "انجام شد!"
        );
    }
}
