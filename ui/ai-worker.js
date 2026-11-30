/* PILLVYN v4.1.0 Off-Main-Thread Voice DSP Worker:
 * Runs Base64 PCM decoding, Software AGC, Xiph RNNoise WASM denoising, 48->16 kHz decimation,
 * ONNX Runtime Web + Silero VAD ONNX inference (with adaptive RMS fallback), utterance endpointing,
 * silence trimming, peak normalization, and 16 kHz WAV encoding completely off the UI thread.
 * Uses fixed circular Float32Array/Int16Array buffers (zero Array.splice GC pressure).
 */
'use strict';

const clamp = (v, a, b) => (v < a ? a : v > b ? b : v);

// DSP handles
let dspReady = false;
let rnnMod = null;
let rnnCtx = 0;
let rnnPtr = 0;
let ortSession = null;
let vadState = null;
let vadCtx = new Float32Array(64);
let vadInputNames = [];

// Fixed ring buffers (no O(n) splice!)
const RING48_CAP = 16384;
const ring48 = new Int16Array(RING48_CAP);
let r48Head = 0, r48Tail = 0, r48Len = 0;

const RING16_CAP = 8192;
const ring16 = new Float32Array(RING16_CAP);
let r16Head = 0, r16Tail = 0, r16Len = 0;

const frame480 = new Float32Array(480);
const vadQueue = [];
let vadDraining = false;

// Mode & speech state
let mode = 'idle'; // 'idle' | 'standby' | 'listening' | 'paused'
let agcPeak = 4800;
let agcGain = 1.0;
let energy = 0;
let vadProb = 0;
let noiseFloor = 0.015;
let lastMeterAt = 0;

// Utterance endpointing (32 ms @ 16 kHz frames) — tuned for snappy wake & natural turn-taking
const PREROLL_FRAMES = 16;     // 512 ms pre-roll so leading syllables are never clipped
const VAD_START_THRESH = 0.36;
const VAD_CONT_THRESH = 0.22;
const preRoll = [];
let inSpeech = false;
let speechChunks = [];
let speechFrames = 0;
let silenceFrames = 0;

function resetBuffers() {
  r48Head = r48Tail = r48Len = 0;
  r16Head = r16Tail = r16Len = 0;
  vadQueue.length = 0;
  inSpeech = false;
  speechChunks = [];
  speechFrames = 0;
  silenceFrames = 0;
  preRoll.length = 0;
  if (vadState) vadState.fill(0);
  vadCtx.fill(0);
  vadProb = 0;
}

function push48(samples) {
  for (let i = 0; i < samples.length; i++) {
    if (r48Len >= RING48_CAP) {
      r48Head = (r48Head + 1) & (RING48_CAP - 1);
      r48Len--;
    }
    ring48[r48Tail] = samples[i];
    r48Tail = (r48Tail + 1) & (RING48_CAP - 1);
    r48Len++;
  }
}

function push16(v) {
  if (r16Len >= RING16_CAP) {
    r16Head = (r16Head + 1) & (RING16_CAP - 1);
    r16Len--;
  }
  ring16[r16Tail] = v;
  r16Tail = (r16Tail + 1) & (RING16_CAP - 1);
  r16Len++;
}

function b64ToInt16(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Int16Array(bytes.buffer);
}

function uint8ToB64(bytes) {
  let bin = '';
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    bin += String.fromCharCode.apply(null, bytes.subarray(i, i + step));
  }
  return btoa(bin);
}

function prepareSpeechChunks(chunks) {
  if (!chunks || !chunks.length) return [];
  let first = 0, last = chunks.length - 1;
  const rmsOf = (arr) => {
    let s = 0;
    for (let i = 0; i < arr.length; i++) s += arr[i] * arr[i];
    return Math.sqrt(s / (arr.length || 1));
  };
  while (first < last && rmsOf(chunks[first]) < 0.012) first++;
  while (last > first && rmsOf(chunks[last]) < 0.012) last--;
  const pad = 5; // 160 ms padding
  const slice = chunks.slice(Math.max(0, first - pad), Math.min(chunks.length, last + pad + 1));

  let peak = 0;
  for (let c = 0; c < slice.length; c++) {
    const arr = slice[c];
    for (let i = 0; i < arr.length; i++) {
      const a = Math.abs(arr[i]);
      if (a > peak) peak = a;
    }
  }
  if (peak < 0.008) return slice;
  const normGain = clamp(0.72 / peak, 0.8, 4.0);
  return slice.map((arr) => {
    const out = new Float32Array(arr.length);
    for (let i = 0; i < arr.length; i++) out[i] = clamp(arr[i] * normGain, -0.98, 0.98);
    return out;
  });
}

function encodeWav16k(chunks) {
  let total = 0;
  for (let c = 0; c < chunks.length; c++) total += chunks[c].length;
  const buf = new ArrayBuffer(44 + total * 2);
  const dv = new DataView(buf);
  const str = (off, s) => { for (let i = 0; i < s.length; i++) dv.setUint8(off + i, s.charCodeAt(i)); };
  str(0, 'RIFF'); dv.setUint32(4, 36 + total * 2, true);
  str(8, 'WAVE'); str(12, 'fmt '); dv.setUint32(16, 16, true);
  dv.setUint16(20, 1, true); dv.setUint16(22, 1, true);
  dv.setUint32(24, 16000, true); dv.setUint32(28, 32000, true);
  dv.setUint16(32, 2, true); dv.setUint16(34, 16, true);
  str(36, 'data'); dv.setUint32(40, total * 2, true);
  let pos = 44;
  for (let c = 0; c < chunks.length; c++) {
    const arr = chunks[c];
    for (let i = 0; i < arr.length; i++) {
      const s = clamp(arr[i], -1, 1);
      dv.setInt16(pos, s < 0 ? Math.round(s * 32768) : Math.round(s * 32767), true);
      pos += 2;
    }
  }
  return uint8ToB64(new Uint8Array(buf));
}

function emitMeter(force) {
  const now = performance.now();
  if (!force && now - lastMeterAt < 65) return; // max ~15 Hz to main thread
  lastMeterAt = now;
  self.postMessage({ type: 'meter', energy, vadProb, agcGain });
}

async function initDsp(base) {
  if (dspReady) {
    self.postMessage({ type: 'init_done', ok: true });
    return;
  }
  try {
    // 1. Official Xiph RNNoise WASM
    const rnnExport = (await import(`${base}/rnnoise.js`)).default;
    rnnMod = await rnnExport({ locateFile: (f) => `${base}/${f}` });
    rnnCtx = rnnMod._rnnoise_create();
    rnnPtr = rnnMod._malloc(480 * 4);

    // 2. ONNX Runtime Web (single-threaded SIMD WASM inside worker — zero main-thread blocking!)
    if (!self.ort) {
      importScripts(`${base}/ort.wasm.min.js`);
    }
    const ort = self.ort;
    if (!ort) throw new Error('ONNX Runtime Web unavailable in worker');
    ort.env.wasm.wasmPaths = `${base}/`;
    ort.env.wasm.numThreads = 1;
    ort.env.wasm.proxy = false;

    // 3. Official Silero VAD ONNX model
    ortSession = await ort.InferenceSession.create(`${base}/silero_vad.onnx`, {
      executionProviders: ['wasm'],
    });
    vadInputNames = ortSession.inputNames || [];
    vadState = new Float32Array(2 * 1 * 128);
    vadCtx = new Float32Array(64);
    dspReady = true;
    self.postMessage({ type: 'init_done', ok: true });
  } catch (e) {
    dspReady = false;
    self.postMessage({ type: 'init_done', ok: false, error: String((e && e.message) || e) });
  }
}

async function runVadFrame(frame512) {
  if (!dspReady || !ortSession) {
    let sq = 0;
    for (let i = 0; i < frame512.length; i++) sq += frame512[i] * frame512[i];
    const rms = Math.sqrt(sq / frame512.length);
    if (rms < noiseFloor * 1.4) noiseFloor = noiseFloor * 0.96 + Math.max(0.006, rms) * 0.04;
    const ratio = rms / Math.max(noiseFloor, 0.012);
    return clamp((ratio - 1.4) / 3.2, 0, 1);
  }
  const ort = self.ort;
  const usesV5 = vadInputNames.includes('state');
  let feeds;
  if (usesV5) {
    const withCtx = new Float32Array(576);
    withCtx.set(vadCtx, 0);
    withCtx.set(frame512, 64);
    vadCtx.set(frame512.subarray(512 - 64), 0);
    feeds = {
      input: new ort.Tensor('float32', withCtx, [1, 576]),
      state: new ort.Tensor('float32', vadState, [2, 1, 128]),
      sr: new ort.Tensor('int64', BigInt64Array.from([16000n]), []),
    };
  } else {
    feeds = {
      input: new ort.Tensor('float32', frame512, [1, 512]),
      sr: new ort.Tensor('int64', BigInt64Array.from([16000n]), [1]),
      h: new ort.Tensor('float32', vadState.subarray(0, 128), [2, 1, 64]),
      c: new ort.Tensor('float32', vadState.subarray(128, 256), [2, 1, 64]),
    };
  }
  const out = await ortSession.run(feeds);
  if (usesV5 && out.stateN) {
    vadState.set(out.stateN.data);
  } else if (out.hn && out.cn) {
    vadState.set(out.hn.data, 0);
    vadState.set(out.cn.data, 128);
  }
  return out.output ? Number(out.output.data[0]) || 0 : 0;
}

async function drainVad() {
  vadDraining = true;
  try {
    while (vadQueue.length) {
      if (mode !== 'listening' && mode !== 'standby') {
        vadQueue.length = 0;
        break;
      }
      const frame = vadQueue.shift();
      const prob = await runVadFrame(frame);
      vadProb = prob;
      emitMeter(false);

      const isStandby = mode === 'standby';
      const endSilFrames = isStandby ? 10 : 15; // ~320 ms snappy wake / ~480 ms fluid conversation
      const maxFrames = isStandby ? 185 : 620;  // ~5.9s wake+cmd / ~20s full prompt

      if (!inSpeech) {
        preRoll.push(frame);
        if (preRoll.length > PREROLL_FRAMES) preRoll.shift();
        if (prob >= VAD_START_THRESH) {
          inSpeech = true;
          speechChunks = preRoll.slice();
          speechFrames = 1;
          silenceFrames = 0;
          if (!isStandby) {
            self.postMessage({ type: 'speech_start' });
          }
        }
      } else {
        speechChunks.push(frame);
        if (prob >= VAD_CONT_THRESH) {
          speechFrames++;
          silenceFrames = 0;
        } else {
          silenceFrames++;
        }
        if (silenceFrames >= endSilFrames || speechChunks.length >= maxFrames) {
          const captured = speechChunks;
          const valid = speechFrames >= 5; // >= 160 ms real voiced speech
          resetBuffers();
          if (valid) {
            const prepared = prepareSpeechChunks(captured);
            const wavB64 = encodeWav16k(prepared);
            const durationMs = prepared.length * 32;
            mode = 'paused'; // pause until main thread finishes STT
            self.postMessage({ type: 'utterance', wavB64, wasStandby: isStandby, durationMs });
          }
          break;
        }
      }
    }
  } catch (e) {
    self.postMessage({ type: 'error', error: String((e && e.message) || e) });
  } finally {
    vadDraining = false;
  }
}

function ingestPcm(b64) {
  if (mode !== 'listening' && mode !== 'standby') return;
  const samples = b64ToInt16(b64);
  push48(samples);

  while (r48Len >= 480) {
    let framePeak = 0;
    for (let i = 0; i < 480; i++) {
      const s = ring48[(r48Head + i) & (RING48_CAP - 1)];
      const a = s < 0 ? -s : s;
      if (a > framePeak) framePeak = a;
    }
    if (framePeak > agcPeak) agcPeak = agcPeak * 0.65 + framePeak * 0.35;
    else agcPeak = agcPeak * 0.988 + framePeak * 0.012;
    agcGain = clamp(12000 / Math.max(agcPeak, 2800), 1.0, 3.5);

    for (let i = 0; i < 480; i++) {
      const s = ring48[(r48Head + i) & (RING48_CAP - 1)];
      frame480[i] = clamp(s * agcGain, -32700, 32700);
    }
    r48Head = (r48Head + 480) & (RING48_CAP - 1);
    r48Len -= 480;

    let clean48 = frame480;
    if (dspReady && rnnMod) {
      const heapOff = rnnPtr >> 2;
      rnnMod.HEAPF32.set(frame480, heapOff);
      rnnMod._rnnoise_process_frame(rnnCtx, rnnPtr, rnnPtr);
      clean48 = rnnMod.HEAPF32.subarray(heapOff, heapOff + 480);
    }

    let sq = 0;
    for (let k = 0; k < 160; k++) {
      const j = k * 3;
      const v = (clean48[j] + clean48[j + 1] + clean48[j + 2]) / (3 * 32768);
      push16(v);
      sq += v * v;
    }
    const rms = Math.sqrt(sq / 160);
    energy = energy * 0.60 + clamp(rms * 14, 0, 1) * 0.40;
  }

  emitMeter(false);

  while (r16Len >= 512) {
    const f512 = new Float32Array(512);
    for (let i = 0; i < 512; i++) {
      f512[i] = ring16[(r16Head + i) & (RING16_CAP - 1)];
    }
    r16Head = (r16Head + 512) & (RING16_CAP - 1);
    r16Len -= 512;
    vadQueue.push(f512);
  }
  if (!vadDraining && vadQueue.length) drainVad();
}

self.onmessage = (ev) => {
  const m = ev.data || {};
  if (m.type === 'init') {
    initDsp(m.baseUrl);
  } else if (m.type === 'mode') {
    const next = m.mode || 'idle';
    if (next !== mode) {
      mode = next;
      if (next !== 'listening' && next !== 'standby') resetBuffers();
      if (next === 'listening') resetBuffers();
    }
  } else if (m.type === 'reset') {
    resetBuffers();
  } else if (m.type === 'pcm') {
    ingestPcm(m.b64);
  }
};
