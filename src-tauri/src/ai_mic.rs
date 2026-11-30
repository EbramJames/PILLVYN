// Native Windows WASAPI microphone capture at 48 kHz mono (exact frame rate expected by RNNoise).
// v4.1.0 Ground-Up Zero-Lag Rebuild:
// - Rust-side adaptive noise/silence gate + 520 ms pre-roll ring buffer in standby wake mode:
//   emits ZERO `ai-pcm` IPC packets during room silence, eliminating WebView2 wakeups & CPU burn.
// - Exponential backoff (2s -> 5s -> 15s -> 30s) + duplicate error suppression when no microphone
//   is attached, eliminating log floods and DOM flicker while auto-recovering on mic hot-plug.
// - Lightweight 10 Hz `ai-level` telemetry only while the AI Settings meter is visible.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use serde_json::json;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use crate::sys;

pub static MIC_ON: AtomicBool = AtomicBool::new(false);
pub static MIC_STANDBY: AtomicBool = AtomicBool::new(true);
pub static MIC_METER: AtomicBool = AtomicBool::new(false);

const TARGET_RATE: usize = 48_000;
const BATCH_SAMPLES: usize = 1_920; // 40 ms @ 48 kHz = 4 RNNoise 10ms frames
const PREROLL_PACKETS: usize = 14; // 14 * 40 ms = 560 ms pre-roll before speech onset
const HANG_PACKETS: usize = 45; // 45 * 40 ms = 1.8 s post-speech hang for snappy standby re-arming

pub fn set_config(on: bool, standby: bool, meter: bool) {
    MIC_STANDBY.store(standby, SeqCst);
    MIC_METER.store(meter, SeqCst);
    MIC_ON.store(on, SeqCst);
}

/// Computes normalized RMS [0.0..1.0] of a little-endian Int16 PCM buffer.
pub(crate) fn pcm_rms(pcm_le: &[u8]) -> f32 {
    let n = pcm_le.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for &ch in pcm_le.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(ch) as f64 / 32768.0;
        sum += s * s;
    }
    (sum / n as f64).sqrt() as f32
}

/// Adaptive energy gate with pre-roll ring buffer used in standby wake-word mode.
pub(crate) struct StandbyGate {
    noise_floor: f32,
    hang_left: usize,
    preroll: VecDeque<Vec<u8>>,
}

impl StandbyGate {
    pub(crate) fn new() -> Self {
        Self {
            noise_floor: 0.008,
            hang_left: 0,
            preroll: VecDeque::with_capacity(PREROLL_PACKETS + 1),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.hang_left = 0;
        self.preroll.clear();
    }

    /// Processes one 40ms Int16 PCM packet. Returns 0 packets during silence, or the pre-roll
    /// burst + active packet on speech onset / hang window.
    pub(crate) fn push(&mut self, packet: Vec<u8>, standby: bool) -> (Vec<Vec<u8>>, f32) {
        let rms = pcm_rms(&packet);
        if !standby {
            self.reset();
            return (vec![packet], rms);
        }

        // Smoothly track ambient room noise only during quiet frames
        if self.hang_left == 0 && rms < (self.noise_floor * 2.0).max(0.018) {
            self.noise_floor = (self.noise_floor * 0.96 + rms * 0.04).clamp(0.0018, 0.035);
        }

        // Responsive low-floor thresholds so quiet & normal microphones trigger wake word effortlessly
        let open_thresh = (self.noise_floor * 2.0).max(0.0045);
        let cont_thresh = (self.noise_floor * 1.45).max(0.0032);

        if self.hang_left > 0 {
            if rms >= cont_thresh {
                self.hang_left = HANG_PACKETS;
            } else {
                self.hang_left -= 1;
            }
            return (vec![packet], rms);
        }

        if rms >= open_thresh {
            self.hang_left = HANG_PACKETS;
            let mut out = Vec::with_capacity(self.preroll.len() + 1);
            while let Some(old) = self.preroll.pop_front() {
                out.push(old);
            }
            out.push(packet);
            return (out, rms);
        }

        if self.preroll.len() >= PREROLL_PACKETS {
            self.preroll.pop_front();
        }
        self.preroll.push_back(packet);
        (Vec::new(), rms)
    }
}

fn friendly_mic_error(err: &windows::core::Error) -> (String, bool) {
    let code = err.code().0 as u32;
    // E_NOTFOUND (0x80070490) or AUDCLNT_E_DEVICE_INVALIDATED (0x88890004)
    if code == 0x8007_0490 {
        ("No microphone detected".into(), true)
    } else if code == 0x8007_0005 {
        (
            "Microphone permission blocked in Windows Settings".into(),
            false,
        )
    } else {
        (format!("Microphone unavailable ({:#010x})", code), false)
    }
}

unsafe fn default_mic(enumerator: &IMMDeviceEnumerator) -> windows::core::Result<IMMDevice> {
    enumerator
        .GetDefaultAudioEndpoint(eCapture, eCommunications)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eCapture, eConsole))
}

unsafe fn capture_loop() -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = default_mic(&enumerator)?;
    let dev_id = sys::pwstr_take(device.GetId()?);
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let pwfx = client.GetMixFormat()?;
    let fmt = std::ptr::read_unaligned(pwfx);
    let (channels, in_rate, bits) = (
        fmt.nChannels as usize,
        fmt.nSamplesPerSec as usize,
        fmt.wBitsPerSample,
    );
    let mut is_float = fmt.wFormatTag == 3;
    if fmt.wFormatTag == 0xFFFE {
        let ext = std::ptr::read_unaligned(pwfx as *const WAVEFORMATEXTENSIBLE);
        is_float = ext.SubFormat.data1 == 3;
    }
    let init = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        0,
        2_000_000, // 200 ms buffer
        0,
        pwfx,
        None,
    );
    CoTaskMemFree(Some(pwfx as *const _));
    init?;
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;

    sys::emit(
        "ai-mic",
        json!({ "active": true, "missing": false, "rate": in_rate }),
    );

    // Linear resampler state from in_rate -> 48_000 Hz mono
    let step = in_rate as f64 / TARGET_RATE as f64;
    let mut frac = 0.0f64;
    let mut prev = 0.0f32;
    let mut have_prev = false;
    let mut out_pcm: Vec<u8> = Vec::with_capacity(BATCH_SAMPLES * 2);
    let mut gate = StandbyGate::new();
    let mut last_check = Instant::now();
    let mut last_level = Instant::now();

    let flush_batch = |buf: &mut Vec<u8>, gate: &mut StandbyGate, last_lvl: &mut Instant| {
        let standby = MIC_STANDBY.load(SeqCst);
        let packet = std::mem::replace(buf, Vec::with_capacity(BATCH_SAMPLES * 2));
        let (to_send, rms) = gate.push(packet, standby);
        if to_send.is_empty() {
            // While gated silent, emit tiny 10 Hz level telemetry ONLY if Settings -> AI meter is open
            if MIC_METER.load(SeqCst) && last_lvl.elapsed() >= Duration::from_millis(100) {
                *last_lvl = Instant::now();
                let energy = (rms * 14.0).clamp(0.0, 1.0);
                sys::emit(
                    "ai-level",
                    json!({ "energy": (energy * 1000.0).round() / 1000.0 }),
                );
            }
        } else {
            for pkt in to_send {
                sys::emit("ai-pcm", sys::b64(&pkt));
            }
        }
    };

    while MIC_ON.load(SeqCst) {
        std::thread::sleep(Duration::from_millis(12));
        loop {
            let frames = cap.GetNextPacketSize()?;
            if frames == 0 {
                break;
            }
            let (mut data, mut got, mut flags) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            cap.GetBuffer(&mut data, &mut got, &mut flags, None, None)?;
            let silent = flags & 2 != 0 || data.is_null();
            let mut mono = Vec::with_capacity(got as usize);
            for f in 0..got as usize {
                let mut s = 0f32;
                if !silent {
                    for c in 0..channels {
                        let i = f * channels + c;
                        s += if is_float && bits == 32 {
                            std::ptr::read_unaligned(data.add(i * 4) as *const f32)
                        } else if bits == 16 {
                            std::ptr::read_unaligned(data.add(i * 2) as *const i16) as f32 / 32768.0
                        } else if bits == 32 {
                            std::ptr::read_unaligned(data.add(i * 4) as *const i32) as f32
                                / 2_147_483_648.0
                        } else {
                            0.0
                        };
                    }
                    s /= channels.max(1) as f32;
                }
                mono.push(s.clamp(-1.0, 1.0));
            }
            cap.ReleaseBuffer(got)?;

            if in_rate == TARGET_RATE {
                for &s in &mono {
                    let q = (s * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                    out_pcm.extend_from_slice(&q.to_le_bytes());
                    if out_pcm.len() >= BATCH_SAMPLES * 2 {
                        flush_batch(&mut out_pcm, &mut gate, &mut last_level);
                    }
                }
            } else if !mono.is_empty() {
                let mut src = Vec::with_capacity(mono.len() + 1);
                src.push(if have_prev { prev } else { mono[0] });
                src.extend_from_slice(&mono);
                prev = *mono.last().unwrap_or(&0.0);
                have_prev = true;

                let max_idx = (src.len() - 1) as f64;
                while frac < max_idx {
                    let idx = frac.floor() as usize;
                    let t = (frac - idx as f64) as f32;
                    let s0 = src[idx];
                    let s1 = src[(idx + 1).min(src.len() - 1)];
                    let s = s0 + (s1 - s0) * t;
                    let q = (s * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                    out_pcm.extend_from_slice(&q.to_le_bytes());
                    if out_pcm.len() >= BATCH_SAMPLES * 2 {
                        flush_batch(&mut out_pcm, &mut gate, &mut last_level);
                    }
                    frac += step;
                }
                frac -= mono.len() as f64;
                if frac < 0.0 {
                    frac = 0.0;
                }
            }
        }

        if last_check.elapsed() > Duration::from_secs(3) {
            last_check = Instant::now();
            let now_id = default_mic(&enumerator)
                .and_then(|d| d.GetId())
                .map(|p| sys::pwstr_take(p))
                .unwrap_or_default();
            if now_id != dev_id {
                break;
            }
        }
    }
    let _ = client.Stop();
    sys::emit("ai-mic", json!({ "active": false, "missing": false }));
    Ok(())
}

pub fn start() {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut last_err: Option<String> = None;
        let mut backoff_ms: u64 = 2_000;

        loop {
            if MIC_ON.load(SeqCst) {
                match capture_loop() {
                    Ok(()) => {
                        last_err = None;
                        backoff_ms = 2_000;
                    }
                    Err(e) => {
                        let (msg, missing) = friendly_mic_error(&e);
                        // Log and emit ONLY once per distinct error — zero log/DOM spam!
                        if last_err.as_deref() != Some(&msg) {
                            sys::log(&format!("ai mic: {msg} ({e})"));
                            sys::emit(
                                "ai-mic",
                                json!({ "active": false, "missing": missing, "error": msg }),
                            );
                            last_err = Some(msg);
                        }
                        // Sleep in 200ms slices so disabling mic responds immediately
                        let deadline = Instant::now() + Duration::from_millis(backoff_ms);
                        while MIC_ON.load(SeqCst) && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(200));
                        }
                        backoff_ms = (backoff_ms * 2).min(30_000);
                    }
                }
            } else {
                // Reset error state when user explicitly toggles mic off and back on later
                if last_err.is_some() {
                    last_err = None;
                    backoff_ms = 2_000;
                }
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_pcm(amp: i16) -> Vec<u8> {
        let mut v = Vec::with_capacity(BATCH_SAMPLES * 2);
        for i in 0..BATCH_SAMPLES {
            let s = if i % 2 == 0 { amp } else { -amp };
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    #[test]
    fn standby_gate_suppresses_silence_and_flushes_preroll_on_speech() {
        let mut gate = StandbyGate::new();
        // 5 silent packets -> 0 emitted
        for _ in 0..5 {
            let (out, rms) = gate.push(synth_pcm(25), true);
            assert!(out.is_empty());
            assert!(rms < 0.005);
        }
        // Speech onset -> emits all 5 pre-roll packets + current speech packet = 6
        let (out, rms) = gate.push(synth_pcm(6000), true);
        assert_eq!(out.len(), 6);
        assert!(rms > 0.1);

        // During hang window, quiet packets continue streaming so VAD detects sentence end
        let (out2, _) = gate.push(synth_pcm(20), true);
        assert_eq!(out2.len(), 1);

        // After hang window expires, silence is gated again (0 packets)
        for _ in 0..HANG_PACKETS {
            let _ = gate.push(synth_pcm(20), true);
        }
        let (out3, _) = gate.push(synth_pcm(20), true);
        assert!(out3.is_empty());
    }

    #[test]
    fn active_listening_bypasses_standby_gate() {
        let mut gate = StandbyGate::new();
        let (out, _) = gate.push(synth_pcm(10), false);
        assert_eq!(out.len(), 1);
    }
}
