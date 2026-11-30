/* PILLVYN v4.1.0 Ground-Up Unified Voice & Smart AI Engine:
 * - Off-main-thread Web Worker DSP (`ai-worker.js`): Software AGC + Xiph RNNoise WASM + ONNX Silero VAD
 * - Rust-side zero-lag standby silence gate + 520ms pre-roll (0% idle IPC/CPU during room silence)
 * - Real-time SSE streaming from GapGPT (`gapgpt-gemma-26b-a4b`) with instant cancellation (`aiCancel`)
 * - Incremental, zero-rebuild DOM patching + safe rich Markdown renderer (code blocks, bold, lists, links)
 * - Full Dynamic Island coordination (32 Windows + Island tools) & streaming sentence-by-sentence Edge Neural TTS
 */
(() => {
'use strict';

const $ = (s) => document.querySelector(s);
const clamp = (v, a, b) => Math.max(a, Math.min(b, v));

const state = {
  status: {
    rnnoise: false, silero: false, whisperBin: false, whisperModel: false,
    dspReady: false, localReady: false, localWhisperReady: false, cloudSttReady: true,
    voiceReady: true, hasKey: true, customKey: false, keyMasked: 'Built-in GapGPT (Active)',
    installing: false, assetUrl: '', model: 'gapgpt-gemma-26b-a4b', modelId: 'small-q5',
    sttEngine: 'auto', fullAccess: true, reasoning: 'fast', sttLang: 'auto',
  },
  install: null,          // { step, pct, done, error }
  mode: 'idle',           // 'idle' | 'standby' | 'listening' | 'transcribing' | 'thinking' | 'speaking'
  active: false,          // whether the AI pill view is active
  micActive: false,
  micMissing: false,
  micError: '',
  dspReady: false,
  dspLoading: false,
  dspError: '',
  energy: 0,
  vadProb: 0,
  agcGain: 1,
  activeTool: '',         // currently running tool name
  liveTools: [],          // [{ name, badge, status }] during an active turn
  streamingText: '',      // live SSE token buffer
  pillText: 'Say “Hello PILLVYN” or ask anything…',
  messages: [],           // [{ id, role: 'user'|'assistant'|'error', text, tools?, lang?, latencyMs?, ts }]
  audio: null,
  listenTimeout: 0,
  busy: false,
  inSpeech: false,
  settingsReady: false,
  lastUserPrompt: '',
  voiceTurnActive: false, // true when the current turn came from Voice (triggers live streaming TTS!)
};

let msgSeq = 0;
let turnGen = 0;
let speakGen = 0;
let lastMicSent = '';
let streamRaf = 0;
let meterRaf = 0;
let meterEls = { mic: null, vad: null, state: null };

// Live streaming TTS pipeline state (starts speaking sentence 1 WHILE GapGPT is still generating sentence 2!)
let streamVoice = {
  active: false,
  gen: 0,
  spokenLen: 0,
  queue: [],     // [{ text, promise }]
  playing: false,
  done: false,
  finishResolve: null,
  spokeAny: false,
};

// ------------------------------------------------------------ Off-Main-Thread DSP Web Worker
let worker = null;
let dspInitPromise = null;
let dspInitResolve = null;

function ensureWorker() {
  if (worker) return worker;
  if (typeof Worker === 'undefined') return null;
  try {
    worker = new Worker('ai-worker.js');
    worker.onmessage = (ev) => {
      const m = ev.data || {};
      if (m.type === 'init_done') {
        state.dspLoading = false;
        state.dspReady = !!m.ok;
        state.dspError = m.ok ? '' : (m.error || 'DSP init failed');
        if (dspInitResolve) { const r = dspInitResolve; dspInitResolve = null; r(state.dspReady); }
        dspInitPromise = null;
        patchAllUi();
      } else if (m.type === 'meter') {
        state.energy = m.energy || 0;
        state.vadProb = m.vadProb || 0;
        state.agcGain = m.agcGain || 1;
        scheduleMeterPaint();
      } else if (m.type === 'speech_start') {
        state.inSpeech = true;
        if (state.mode === 'listening') {
          clearTimeout(state.listenTimeout);
          setPillText('Hearing you…');
          patchStatusBar();
        }
      } else if (m.type === 'utterance') {
        state.inSpeech = false;
        handleFinishedUtterance(m.wavB64, !!m.wasStandby);
      } else if (m.type === 'error') {
        state.dspError = m.error || 'DSP error';
        patchSettingsCard();
      }
    };
    worker.onerror = (e) => {
      state.dspError = (e && e.message) || 'Audio worker error';
      state.dspLoading = false;
      if (dspInitResolve) { const r = dspInitResolve; dspInitResolve = null; r(false); }
      dspInitPromise = null;
      patchSettingsCard();
    };
  } catch (e) {
    state.dspError = String((e && e.message) || e);
    worker = null;
  }
  return worker;
}

function workerSetMode(m) {
  const w = ensureWorker();
  if (w) w.postMessage({ type: 'mode', mode: m });
}

function ensureDsp() {
  if (state.dspReady) return Promise.resolve(true);
  if (dspInitPromise) return dspInitPromise;
  const base = state.status.assetUrl;
  if (!base || !state.status.rnnoise || !state.status.silero) return Promise.resolve(false);
  const w = ensureWorker();
  if (!w) return Promise.resolve(false);

  state.dspLoading = true;
  state.dspError = '';
  dspInitPromise = new Promise((resolve) => {
    dspInitResolve = resolve;
    w.postMessage({ type: 'init', baseUrl: base });
    setTimeout(() => {
      if (dspInitResolve) {
        state.dspLoading = false;
        state.dspError = 'DSP init timed out';
        const r = dspInitResolve; dspInitResolve = null; dspInitPromise = null;
        r(false);
        patchSettingsCard();
      }
    }, 15000);
  });
  return dspInitPromise;
}

// Utility preserved for tests & external callers
function encodeWav16k(chunks) {
  let total = 0;
  for (const c of chunks) total += c.length;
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
  for (const c of chunks) {
    for (let i = 0; i < c.length; i++) {
      const s = clamp(c[i], -1, 1);
      dv.setInt16(pos, s < 0 ? Math.round(s * 32768) : Math.round(s * 32767), true);
      pos += 2;
    }
  }
  const bytes = new Uint8Array(buf);
  let bin = '';
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

// ------------------------------------------------------------ Throttled Meter & Orb Updates (rAF, zero querySelector spam)
function bindMeterEls() {
  meterEls.mic = $('#ai-mic-meter-fill');
  meterEls.vad = $('#ai-vad-meter-fill');
  meterEls.state = $('#ai-meter-state');
}

function scheduleMeterPaint() {
  if (meterRaf) return;
  meterRaf = requestAnimationFrame(() => {
    meterRaf = 0;
    if (state.active) {
      const orb = $('#ai-orb');
      if (orb) orb.style.setProperty('--e', (1 + state.energy * 0.46).toFixed(3));
      const wave = $('#ai-wave');
      if (wave) wave.style.setProperty('--lvl', clamp(state.energy, 0.08, 1).toFixed(3));
    }
    if (meterEls.mic && meterEls.mic.isConnected) {
      meterEls.mic.style.width = Math.round(clamp(state.energy * 100, 0, 100)) + '%';
    }
    if (meterEls.vad && meterEls.vad.isConnected) {
      const pct = Math.round(clamp(state.vadProb * 100, 0, 100));
      meterEls.vad.style.width = pct + '%';
      meterEls.vad.classList.toggle('hot', state.vadProb >= 0.40);
    }
    if (meterEls.state && meterEls.state.isConnected) {
      meterEls.state.textContent = state.micMissing
        ? 'No mic detected'
        : !state.micActive
          ? 'Mic idle'
          : state.vadProb >= 0.40
            ? `Speech (${Math.round(state.vadProb * 100)}%)`
            : state.mode === 'standby'
              ? `Wake standby (${state.agcGain.toFixed(1)}×${state.dspReady ? '' : ' · RMS'})`
              : `Listening (${Math.round(state.vadProb * 100)}%)`;
    }
  });
}

// ------------------------------------------------------------ Safe Rich Markdown Renderer (Zero XSS, RTL/LTR auto)
function appendInlineNodes(parent, text) {
  // Tokenize inline code, bold, italic, markdown links, and bare https URLs safely
  const re = /(`[^`\n]+`|\*\*[^*\n]+\*\*|\*[^*\n]+\*|\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)|(https?:\/\/[^\s<>()]+))/g;
  let last = 0, m;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    const tok = m[0];
    if (tok.startsWith('`')) {
      const code = document.createElement('code');
      code.className = 'ai-icode';
      code.dir = 'ltr';
      code.textContent = tok.slice(1, -1);
      parent.appendChild(code);
    } else if (tok.startsWith('**')) {
      const strong = document.createElement('strong');
      strong.textContent = tok.slice(2, -2);
      parent.appendChild(strong);
    } else if (tok.startsWith('*')) {
      const em = document.createElement('em');
      em.textContent = tok.slice(1, -1);
      parent.appendChild(em);
    } else if (tok.startsWith('[')) {
      const a = document.createElement('button');
      a.className = 'ai-link';
      a.type = 'button';
      a.textContent = m[2];
      a.title = m[3];
      const href = m[3];
      a.addEventListener('click', (e) => { e.stopPropagation(); window.pillvyn.openUrl(href); });
      parent.appendChild(a);
    } else if (m[4]) {
      const href = m[4].replace(/[.,;:!?)]+$/, '');
      const trail = m[4].slice(href.length);
      const a = document.createElement('button');
      a.className = 'ai-link';
      a.type = 'button';
      a.dir = 'ltr';
      a.textContent = href.replace(/^https?:\/\/(www\.)?/, '');
      a.title = href;
      a.addEventListener('click', (e) => { e.stopPropagation(); window.pillvyn.openUrl(href); });
      parent.appendChild(a);
      if (trail) parent.appendChild(document.createTextNode(trail));
    }
    last = m.index + tok.length;
  }
  if (last < text.length) parent.appendChild(document.createTextNode(text.slice(last)));
}

function renderRichMarkdown(container, raw) {
  container.textContent = '';
  const text = String(raw || '').replace(/\r\n/g, '\n');
  if (!text) return;

  // Split by fenced code blocks first
  const parts = text.split(/(```[a-zA-Z0-9_+-]*\n[\s\S]*?```)/g);
  for (const part of parts) {
    if (!part) continue;
    const fence = /^```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```$/.exec(part);
    if (fence) {
      const lang = fence[1] || 'code';
      const codeBody = fence[2].replace(/\n$/, '');
      const wrap = document.createElement('div');
      wrap.className = 'ai-code-wrap';
      wrap.dir = 'ltr';
      const bar = document.createElement('div');
      bar.className = 'ai-code-bar';
      const lbl = document.createElement('span');
      lbl.textContent = lang;
      const cp = document.createElement('button');
      cp.type = 'button';
      cp.className = 'ai-code-cp';
      cp.textContent = 'Copy';
      cp.addEventListener('click', (e) => {
        e.stopPropagation();
        window.pillvyn.copy(codeBody);
        cp.textContent = 'Copied';
        setTimeout(() => { cp.textContent = 'Copy'; }, 1200);
      });
      bar.append(lbl, cp);
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      code.textContent = codeBody;
      pre.appendChild(code);
      wrap.append(bar, pre);
      container.appendChild(wrap);
      continue;
    }

    const lines = part.split('\n');
    let listEl = null;
    const flushList = () => { if (listEl) { container.appendChild(listEl); listEl = null; } };

    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (!line) { flushList(); continue; }
      const bullet = /^(?:[-•*]|(\d+)[.)])\s+(.+)$/.exec(line);
      if (bullet) {
        const tag = bullet[1] ? 'ol' : 'ul';
        if (!listEl || listEl.tagName.toLowerCase() !== tag) {
          flushList();
          listEl = document.createElement(tag);
          listEl.className = 'ai-md-list';
          listEl.dir = 'auto';
        }
        const li = document.createElement('li');
        li.dir = 'auto';
        appendInlineNodes(li, bullet[2]);
        listEl.appendChild(li);
      } else {
        flushList();
        const heading = /^#{1,3}\s+(.+)$/.exec(line);
        const p = document.createElement(heading ? 'div' : 'p');
        p.className = heading ? 'ai-md-h' : 'ai-md-p';
        p.dir = 'auto';
        appendInlineNodes(p, heading ? heading[1] : line);
        container.appendChild(p);
      }
    }
    flushList();
  }
}

// ------------------------------------------------------------ STT -> Wake Word -> GapGPT (SSE) -> Edge TTS
async function handleFinishedUtterance(wavB64, wasStandby) {
  if (!wavB64 || state.busy) return;
  state.busy = true;
  try {
    if (!wasStandby) setMode('transcribing', 'Transcribing…');
    const stt = await window.pillvyn.aiTranscribe(wavB64);
    if (!stt || !stt.ok || !stt.text) {
      if (wasStandby) {
        if (state.mode === 'standby') workerSetMode('standby');
        return;
      }
      setMode('listening', (stt && stt.error) ? stt.error : 'Didn’t catch that — try again');
      armListenTimeout(8000);
      return;
    }

    const spoken = stt.text.trim();
    if (wasStandby) {
      if (!stt.wakeMatched) {
        if (state.mode === 'standby') workerSetMode('standby');
        return;
      }
      const pv = window.__pillvyn;
      if (pv) { pv.triggerSheen(); pv.chime('wake'); }
      const cmd = (stt.wakeCommand || '').trim();
      state.active = true;
      if (pv) {
        pv.st.holdUntil = Date.now() + 20000;
        pv.setStack(true, 'ai');
        pv.render();
      }
      if (cmd.length >= 2) {
        await sendText(cmd, { fromVoice: true });
      } else {
        const isFa = stt.language === 'fa' || /[\u0600-\u06FF]/.test(spoken);
        setMode('listening', isFa ? 'جانم؟ بگو گوش می‌دم…' : 'Yes? I’m listening…');
        armListenTimeout(10000);
      }
      return;
    }

    const finalText = stt.wakeMatched && stt.wakeCommand ? stt.wakeCommand.trim() : spoken;
    if (!finalText) {
      setMode('listening', 'Listening…');
      armListenTimeout(9000);
      return;
    }
    await sendText(finalText, { fromVoice: true });
  } finally {
    state.busy = false;
    if (state.mode === 'standby') workerSetMode('standby');
    else if (state.mode === 'listening') workerSetMode('listening');
    syncMicWant();
  }
}

function shouldSpeakReply(opts = {}) {
  if (opts.speak === true) return true;
  if (opts.speak === false) return false;
  const pv = window.__pillvyn;
  const s = (pv && pv.st && pv.st.settings) || {};
  const policy = s.aiVoiceReply || (s.aiTtsAuto === false ? 'off' : 'voice-only');
  if (policy === 'off') return false;
  if (policy === 'always') return true;
  // Default 'voice-only': text chat NEVER talks aloud; voice calls ALWAYS speak back!
  return !!opts.fromVoice;
}

function liveClientContext(inputMode) {
  const pv = window.__pillvyn;
  const d = new Date();
  const time = String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');
  const date = $('#t-date') ? $('#t-date').textContent : d.toDateString();
  const m = pv && pv.st && pv.st.media;
  const media = m && m.active ? `${m.title || ''}${m.artist ? ' - ' + m.artist : ''}${m.playing ? ' (playing)' : ' (paused)'}` : '';
  let timer = 'idle';
  if (pv && pv.timer) {
    const leftMs = pv.timer.running ? Math.max(0, pv.timer.endAt - Date.now()) : pv.timer.left;
    const mins = Math.floor(leftMs / 60000), secs = Math.floor((leftMs % 60000) / 1000);
    if (pv.timer.running) timer = `running (${mins}m ${secs}s left)`;
    else if (pv.timer.done) timer = 'finished';
  }
  const n = pv && pv.st && pv.st.net;
  const net = n ? (!n.online ? 'offline' : n.vpn ? 'VPN: ' + n.vpn : n.proxy ? 'proxy' : 'online') : 'online';
  const hist = (pv && typeof pv.recentNotifs === 'function') ? pv.recentNotifs() : '';
  return { time, date, media, timer, net, notifs: hist, inputMode: inputMode || 'text' };
}

function startStreamVoicePipeline() {
  stopSpeaking();
  streamVoice = {
    active: true,
    gen: speakGen,
    spokenLen: 0,
    queue: [],
    playing: false,
    done: false,
    finishResolve: null,
    spokeAny: false,
  };
}

function enqueueStreamSentence(sentence) {
  const clean = String(sentence || '').trim();
  if (!clean || !streamVoice.active || streamVoice.gen !== speakGen) return;
  const pv = window.__pillvyn;
  const s = (pv && pv.st && pv.st.settings) || {};
  const vol = Number.isFinite(Number(s.aiTtsVolume)) ? Number(s.aiTtsVolume) : 90;
  const rate = Number.isFinite(Number(s.aiTtsRate)) ? Number(s.aiTtsRate) : 8;
  const promise = window.pillvyn.aiTts(clean, null, rate, vol);
  streamVoice.queue.push({ text: clean, promise, vol });
  drainStreamVoiceQueue();
}

async function drainStreamVoiceQueue() {
  if (streamVoice.playing) return;
  streamVoice.playing = true;
  const myGen = streamVoice.gen;
  try {
    while (streamVoice.active && myGen === speakGen && streamVoice.queue.length) {
      const item = streamVoice.queue.shift();
      const res = await item.promise;
      if (!streamVoice.active || myGen !== speakGen) break;
      if (res && res.ok && res.audioB64) {
        streamVoice.spokeAny = true;
        if (state.mode !== 'speaking') setMode('speaking', item.text);
        await playB64Audio(res.audioB64, res.mime, item.vol, myGen);
      }
    }
  } finally {
    streamVoice.playing = false;
    if (streamVoice.done && !streamVoice.queue.length) {
      streamVoice.active = false;
      if (myGen === speakGen && state.mode === 'speaking') {
        setMode(wantStandby() ? 'standby' : 'idle', state.pillText);
      }
      if (streamVoice.finishResolve) {
        const r = streamVoice.finishResolve;
        streamVoice.finishResolve = null;
        r(streamVoice.spokeAny && myGen === speakGen);
      }
    }
  }
}

function feedStreamVoiceDelta(fullText) {
  if (!streamVoice.active || streamVoice.gen !== speakGen) return;
  // Handle tool-call round resets where a fresh assistant stream starts shorter than previous buffer
  if (fullText.length < streamVoice.spokenLen) streamVoice.spokenLen = 0;
  const rem = fullText.slice(streamVoice.spokenLen);
  // Require whitespace after ASCII . ! ? so filenames ("settings.json") or versions ("v4.2") never split mid-token
  const re = /([.!?؟。！？।]+\s+|[\u061f\u3002\uff01\uff1f\u0964]+|\n+)/g;
  let m;
  let lastEnd = 0;
  while ((m = re.exec(rem)) !== null) {
    const end = m.index + m[0].length;
    const prefix = fullText.slice(0, streamVoice.spokenLen + end);
    // Never enqueue mid-code-block text
    if (((prefix.match(/```/g) || []).length % 2) === 1) continue;
    const candidate = rem.slice(lastEnd, end).trim();
    if (candidate.length >= 16) {
      enqueueStreamSentence(candidate);
      lastEnd = end;
    }
  }
  if (lastEnd > 0) streamVoice.spokenLen += lastEnd;
}

function finishStreamVoice(fullReply) {
  return new Promise((resolve) => {
    if (!streamVoice.active || streamVoice.gen !== speakGen) {
      resolve(false);
      return;
    }
    const tail = String(fullReply || '').slice(streamVoice.spokenLen).trim();
    if (tail) {
      const pieces = splitSentences(tail);
      for (const p of pieces) enqueueStreamSentence(p);
      streamVoice.spokenLen = String(fullReply || '').length;
    }
    streamVoice.done = true;
    if (!streamVoice.playing && !streamVoice.queue.length) {
      streamVoice.active = false;
      const ok = streamVoice.spokeAny && streamVoice.gen === speakGen;
      if (state.mode === 'speaking') setMode(wantStandby() ? 'standby' : 'idle', fullReply || 'Done');
      resolve(ok);
    } else {
      streamVoice.finishResolve = resolve;
      drainStreamVoiceQueue();
    }
  });
}

function cancelGeneration() {
  if (state.mode === 'thinking' || state.mode === 'transcribing') {
    turnGen++;
    state.voiceTurnActive = false;
    window.pillvyn.aiCancel();
    const partial = state.streamingText.trim();
    state.streamingText = '';
    state.activeTool = '';
    state.liveTools = [];
    if (partial) {
      state.messages.push({ id: ++msgSeq, role: 'assistant', text: partial + ' …', tools: [], ts: Date.now() });
    }
    setMode(wantStandby() ? 'standby' : 'idle', 'Stopped');
    patchAllUi();
  }
}

function stopAll() {
  cancelGeneration();
  stopSpeaking();
}

async function sendText(raw, opts = {}) {
  const text = String(raw || '').trim();
  if (!text) return null;
  stopAll();
  clearTimeout(state.listenTimeout);
  const myTurn = ++turnGen;
  const wantVoiceOut = shouldSpeakReply(opts);

  state.active = true;
  state.voiceTurnActive = wantVoiceOut;
  state.lastUserPrompt = text;
  state.activeTool = '';
  state.liveTools = [];
  state.streamingText = '';

  if (wantVoiceOut) {
    startStreamVoicePipeline();
  }

  const pv = window.__pillvyn;
  if (pv) {
    pv.st.holdUntil = Date.now() + 28000;
    if (!pv.st.stackOpen) pv.setStack(true, 'ai');
    pv.render();
  }

  state.messages.push({ id: ++msgSeq, role: 'user', text, fromVoice: !!opts.fromVoice, ts: Date.now() });
  if (state.messages.length > 48) state.messages.shift();
  setMode('thinking', text);
  patchPanel(true);

  const t0 = performance.now();
  const res = await window.pillvyn.aiChat(text, liveClientContext(opts.fromVoice ? 'voice' : 'text'));
  if (myTurn !== turnGen) return { ok: false, cancelled: true };

  const latencyMs = Number(res && res.ms) || Math.round(performance.now() - t0);
  state.activeTool = '';
  state.liveTools = [];
  state.streamingText = '';

  if (res && res.cancelled) {
    state.voiceTurnActive = false;
    stopSpeaking();
    setMode(wantStandby() ? 'standby' : 'idle', 'Stopped');
    patchPanel(false);
    return res;
  }

  if (!res || !res.ok) {
    state.voiceTurnActive = false;
    stopSpeaking();
    const err = (res && res.error) || 'Could not reach GapGPT';
    state.messages.push({ id: ++msgSeq, role: 'error', text: err, ts: Date.now() });
    setMode(wantStandby() ? 'standby' : 'idle', err);
    patchPanel(true);
    return res;
  }

  const reply = (res.reply || '').trim();
  state.messages.push({
    id: ++msgSeq,
    role: 'assistant',
    text: reply,
    tools: Array.isArray(res.tools) ? res.tools : [],
    lang: res.lang || 'en',
    latencyMs,
    ts: Date.now(),
  });
  if (state.messages.length > 48) state.messages.shift();

  let spokeCleanly = false;
  if (reply && wantVoiceOut) {
    // Finish any remaining tail after real-time sentence-1 streaming TTS!
    if (streamVoice.active) {
      patchPanel(true);
      spokeCleanly = await finishStreamVoice(reply);
    } else {
      const tRes = await speak(reply);
      spokeCleanly = !!(tRes && tRes.ok && !tRes.cancelled);
    }
    if (myTurn === turnGen && state.mode !== 'listening') {
      setMode(wantStandby() ? 'standby' : 'idle', reply || 'Done');
    }
  } else {
    // Text chat -> strictly silent text-only reply!
    stopSpeaking();
    setMode(wantStandby() ? 'standby' : 'idle', reply || 'Done');
  }
  state.voiceTurnActive = false;
  patchPanel(true);

  // Natural conversational follow-up after voice interaction
  if (myTurn === turnGen && opts.fromVoice && spokeCleanly && state.active && state.status.voiceReady && !state.micMissing) {
    workerSetMode('listening');
    setMode('listening', 'Listening for follow-up…');
    armListenTimeout(7500);
  }
  return res;
}

function regenerateLast() {
  if (!state.lastUserPrompt || state.mode === 'thinking') return;
  sendText(state.lastUserPrompt);
}

// ------------------------------------------------------------ All-Language Sentence-by-Sentence Streaming Edge TTS
function splitSentences(raw) {
  const cleaned = String(raw || '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/https?:\/\/\S+/g, ' ')
    .replace(/[*_`~#>•▪◦]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return [];

  // Supports sentence terminators across ALL scripts (Latin, Persian/Arabic, CJK, Devanagari)
  const parts = cleaned.split(/(?<=[.!?؟。！？।])\s+|\n+/).map((s) => s.trim()).filter(Boolean);
  const chunks = [];
  for (const p of parts) {
    const prev = chunks.length ? chunks[chunks.length - 1] : '';
    if (chunks.length && (prev.length < 22 || p.length < 20) && prev.length + p.length < 240) {
      chunks[chunks.length - 1] += ' ' + p;
    } else if (p.length > 260) {
      const subs = p.split(/(?<=[,،;؛:、])\s*/);
      let acc = '';
      for (const sub of subs) {
        if (acc && acc.length + sub.length > 220) { chunks.push(acc.trim()); acc = sub; }
        else acc = acc ? acc + ' ' + sub : sub;
      }
      if (acc.trim()) chunks.push(acc.trim());
    } else {
      chunks.push(p);
    }
  }
  return chunks.length ? chunks : [cleaned];
}

function stopSpeaking() {
  speakGen++;
  streamVoice.active = false;
  streamVoice.queue = [];
  streamVoice.done = true;
  if (streamVoice.finishResolve) {
    const r = streamVoice.finishResolve;
    streamVoice.finishResolve = null;
    r(false);
  }
  if (state.audio) {
    try {
      state.audio.onended = null;
      state.audio.onerror = null;
      state.audio.pause();
      state.audio.src = '';
    } catch { /* ignore */ }
    state.audio = null;
  }
  if (state.mode === 'speaking') {
    setMode(wantStandby() ? 'standby' : 'idle', state.pillText);
  }
  syncMicWant();
}

function playB64Audio(audioB64, mime, vol, myGen) {
  return new Promise((resolve) => {
    if (myGen !== speakGen) { resolve(false); return; }
    try {
      const audio = new Audio(`data:${mime || 'audio/mpeg'};base64,${audioB64}`);
      audio.volume = clamp(vol / 100, 0, 1);
      state.audio = audio;
      const done = (ok) => {
        if (state.audio === audio) state.audio = null;
        resolve(ok && myGen === speakGen);
      };
      audio.onended = () => done(true);
      audio.onerror = () => done(false);
      const p = audio.play();
      if (p && p.catch) p.catch(() => done(false));
    } catch {
      resolve(false);
    }
  });
}

async function speak(text, opts = {}) {
  const clean = String(text || '').trim();
  if (!clean) return { ok: false, error: 'empty text' };
  stopSpeaking();
  const myGen = speakGen;
  setMode('speaking', clean);

  const pv = window.__pillvyn;
  const s = (pv && pv.st && pv.st.settings) || {};
  const vol = opts.volume !== undefined ? opts.volume : (Number.isFinite(Number(s.aiTtsVolume)) ? Number(s.aiTtsVolume) : 90);
  const rate = opts.rate !== undefined ? opts.rate : (Number.isFinite(Number(s.aiTtsRate)) ? Number(s.aiTtsRate) : 8);
  const voice = opts.voice || null;

  const chunks = opts.single ? [clean] : splitSentences(clean);
  if (!chunks.length) {
    setMode(wantStandby() ? 'standby' : 'idle', clean);
    return { ok: false, error: 'empty text' };
  }

  let firstRes = null;
  let nextPromise = window.pillvyn.aiTts(chunks[0], voice, rate, vol);

  for (let i = 0; i < chunks.length; i++) {
    if (myGen !== speakGen) return { ok: false, cancelled: true };
    const curRes = await nextPromise;
    if (myGen !== speakGen) return { ok: false, cancelled: true };
    if (i + 1 < chunks.length) {
      nextPromise = window.pillvyn.aiTts(chunks[i + 1], voice, rate, vol);
    }
    if (!firstRes) firstRes = curRes;
    if (!curRes || !curRes.ok || !curRes.audioB64) continue;
    await playB64Audio(curRes.audioB64, curRes.mime, vol, myGen);
  }

  if (myGen === speakGen && state.mode === 'speaking') {
    setMode(wantStandby() ? 'standby' : 'idle', clean);
  }
  syncMicWant();
  if (!firstRes) return { ok: false, error: 'TTS failed' };
  return { ...firstRes, chunks: chunks.length, cancelled: myGen !== speakGen };
}

// ------------------------------------------------------------ Mode, Mic, and Incremental UI Sync
function wantStandby() {
  const pv = window.__pillvyn;
  if (!state.settingsReady) return false;
  const wakeOn = !pv || !pv.st || !pv.st.settings ? true : pv.st.settings.aiWakeWord !== false;
  return !!(wakeOn && state.status.rnnoise && state.status.silero);
}

function isMeterVisible() {
  const pv = window.__pillvyn;
  return !!(pv && pv.st.stackOpen && pv.st.stackKind === 'settings' && pv.st.settingsTab === 'ai');
}

function syncMicWant() {
  const wantListen = state.mode === 'listening' && state.status.voiceReady;
  const wantWake = state.mode === 'standby' && state.status.rnnoise && state.status.silero;
  const needMic = wantListen || wantWake;
  const standby = !wantListen;
  const meter = isMeterVisible();

  if (needMic && state.status.rnnoise && state.status.silero && !state.dspReady && !state.dspLoading) {
    ensureDsp().then(() => syncMicWant());
  }

  const enable = needMic && (state.dspReady || wantListen);
  workerSetMode(enable ? (standby ? 'standby' : 'listening') : 'paused');

  const sig = `${enable ? 1 : 0}|${standby ? 1 : 0}|${meter ? 1 : 0}`;
  if (sig !== lastMicSent) {
    lastMicSent = sig;
    window.pillvyn.aiSetMic(enable, standby, meter);
  }
}

function armListenTimeout(ms = 10000) {
  clearTimeout(state.listenTimeout);
  state.listenTimeout = setTimeout(() => {
    if (state.mode === 'listening' && !state.inSpeech) {
      setMode(wantStandby() ? 'standby' : 'idle', 'Say “Hello PILLVYN” or ask anything…');
      syncMicWant();
    }
  }, ms);
}

function stripMdForPill(raw) {
  return String(raw || '')
    .replace(/```[\s\S]*?```/g, ' [code] ')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/[*_`~#>]+/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function setPillText(txt) {
  state.pillText = stripMdForPill(txt);
  const el = $('#ai-pill-text');
  if (el && el.firstElementChild && el.firstElementChild.textContent !== state.pillText) {
    el.firstElementChild.textContent = state.pillText;
    if (state.active && window.__pillvyn) window.__pillvyn.render();
  }
}

function syncHeaderControls() {
  const busy = state.mode === 'thinking' || state.mode === 'transcribing';
  const sendBtn = $('#ai-head-send');
  if (sendBtn && window.__pillvyn) {
    sendBtn.classList.toggle('stopping', busy);
    sendBtn.title = busy ? 'Stop generation' : 'Send (Enter)';
    window.__pillvyn.setIcon(sendBtn, busy ? 'stop' : 'send');
  }
  const micBtn = $('#ai-head-mic');
  if (micBtn) {
    micBtn.classList.toggle('live', state.mode === 'listening');
    micBtn.classList.toggle('muted-mic', state.micMissing);
    micBtn.title = state.micMissing
      ? 'No microphone detected — connect a mic or type your message'
      : state.mode === 'listening'
        ? 'Stop listening'
        : 'Voice input (RNNoise + Silero VAD + Whisper)';
  }
}

function setMode(next, text) {
  state.mode = next;
  if (text !== undefined) setPillText(text);
  const orb = $('#ai-orb');
  const wave = $('#ai-wave');
  const lbl = $('#ai-pill-state');
  const stopBtn = $('#ai-pill-stop');
  const micBtn = $('#ai-pill-mic');
  const wakeDot = $('#i-wake');
  if (orb) orb.className = next;
  if (wave) wave.className = 'ai-wave ' + next;
  if (lbl) {
    lbl.textContent =
      next === 'listening' ? 'Listening'
      : next === 'transcribing' ? 'Voice'
      : next === 'thinking' ? (state.activeTool ? 'Action' : state.streamingText ? 'Live' : 'Gemma 4')
      : next === 'speaking' ? 'Speaking'
      : next === 'standby' ? 'Wake Ready'
      : 'PILLVYN AI';
  }
  const canStop = next === 'speaking' || next === 'thinking' || next === 'transcribing';
  if (stopBtn) {
    stopBtn.classList.toggle('hidden', !canStop);
    stopBtn.title = next === 'speaking' ? 'Stop speaking' : 'Stop generation';
  }
  if (micBtn) micBtn.classList.toggle('active', next === 'listening');
  if (wakeDot) wakeDot.classList.toggle('on', !state.micMissing && (next === 'standby' || next === 'listening'));
  const tBtn = $('#t-ai');
  if (tBtn) tBtn.classList.toggle('ai-live', next === 'listening' || next === 'thinking' || next === 'speaking' || (next === 'standby' && !state.micMissing));
  syncMicWant();
  syncHeaderControls();
  patchPanel(false);
  const pv = window.__pillvyn;
  if (pv) pv.render();
}

// ------------------------------------------------------------ Incremental AI Panel Mount & Patch (Zero DOM Destruction!)
function svgIcon(name) {
  return window.__pillvyn && window.__pillvyn.svg ? window.__pillvyn.svg(name) : '';
}

function statusDescriptor() {
  const modelShort = (state.status.model || 'gapgpt-gemma-26b-a4b').replace(/^gapgpt-/, '');
  if (state.install && !state.install.done) {
    return { cls: 'warn', text: `${state.install.step || 'Installing…'} (${state.install.pct || 0}%)` };
  }
  if (state.mode === 'listening') return { cls: 'live', text: state.inSpeech ? 'Hearing speech…' : 'Listening — speak any language' };
  if (state.mode === 'transcribing') return { cls: 'live', text: 'Recognizing speech…' };
  if (state.mode === 'thinking') {
    return { cls: 'busy', text: state.activeTool ? `Running ${state.activeTool}…` : state.streamingText ? 'Streaming response…' : 'Gemma 4 thinking…' };
  }
  if (state.mode === 'speaking') return { cls: 'live', text: 'Speaking · Multilingual Neural Voice' };
  if (state.micMissing) return { cls: 'soft', text: `${modelShort} · Text chat ready (no mic detected)` };
  if (state.mode === 'standby') return { cls: 'ok', text: `${modelShort} · Wake ready · All languages` };
  return { cls: 'ok', text: `${modelShort} · Ready · Text chat silent, Voice speaks` };
}

function patchStatusBar() {
  const bar = $('#ai-status-bar');
  if (!bar) return;
  const info = statusDescriptor();
  const dot = bar.querySelector('.ai-sdot');
  const txt = bar.querySelector('.ai-stxt');
  if (dot) dot.className = 'ai-sdot ' + info.cls;
  if (txt && txt.textContent !== info.text) txt.textContent = info.text;
}

function createMessageEl(m, isLastAssistant) {
  const row = document.createElement('div');
  row.className = 'row set ai-msg ' + (m.role === 'user' ? 'user' : m.role === 'error' ? 'err' : 'bot');
  row.dataset.mid = String(m.id);

  if (m.role === 'user' && m.fromVoice) {
    const vtag = document.createElement('div');
    vtag.className = 'ai-voice-tag';
    vtag.innerHTML = svgIcon('mic') + '<span>Voice</span>';
    row.appendChild(vtag);
  }

  if (m.tools && m.tools.length) {
    const tb = document.createElement('div');
    tb.className = 'ai-tools';
    m.tools.forEach((t) => {
      const c = document.createElement('span');
      c.className = 'ai-tool-chip';
      c.textContent = '✓ ' + t;
      tb.appendChild(c);
    });
    row.appendChild(tb);
  }

  const txt = document.createElement('div');
  txt.className = 'ai-msg-txt';
  txt.dir = 'auto';
  if (m.role === 'assistant') renderRichMarkdown(txt, m.text);
  else txt.textContent = m.text;
  row.appendChild(txt);

  if (m.role === 'assistant' && m.text) {
    const bar = document.createElement('div');
    bar.className = 'ai-msg-acts';
    const spk = document.createElement('button');
    spk.type = 'button';
    spk.title = 'Speak with Edge TTS';
    spk.innerHTML = svgIcon('volume') + '<span>Speak</span>';
    spk.addEventListener('click', () => speak(m.text));

    const cp = document.createElement('button');
    cp.type = 'button';
    cp.title = 'Copy reply';
    cp.innerHTML = svgIcon('copy') + '<span>Copy</span>';
    cp.addEventListener('click', () => {
      window.pillvyn.copy(m.text);
      if (window.__pillvyn) window.__pillvyn.flash('Copied reply');
    });

    const pin = document.createElement('button');
    pin.type = 'button';
    pin.title = 'Save to Quick Notes';
    pin.innerHTML = svgIcon('jot') + '<span>Pin</span>';
    pin.addEventListener('click', () => {
      window.pillvyn.noteSave(null, m.text.slice(0, 600), 0);
      if (window.__pillvyn) { window.__pillvyn.chime('tick'); window.__pillvyn.flash('Saved to Notes'); }
    });

    bar.append(spk, cp, pin);
    if (isLastAssistant) {
      const retry = document.createElement('button');
      retry.type = 'button';
      retry.className = 'ai-retry-btn';
      retry.title = 'Regenerate response';
      retry.innerHTML = svgIcon('reset') + '<span>Retry</span>';
      retry.addEventListener('click', regenerateLast);
      bar.appendChild(retry);
    }
    if (m.latencyMs) {
      const lat = document.createElement('span');
      lat.className = 'ai-lat dim';
      lat.textContent = (m.latencyMs / 1000).toFixed(1) + 's';
      bar.appendChild(lat);
    }
    row.appendChild(bar);
  }
  return row;
}

function mountPanel(stackList) {
  stackList.textContent = '';

  const stage = document.createElement('div');
  stage.id = 'ai-stage';
  stage.className = 'ai-stage';

  // Compact themed live status bar
  const sbar = document.createElement('div');
  sbar.id = 'ai-status-bar';
  sbar.className = 'ai-status-bar';
  const sdot = document.createElement('i');
  sdot.className = 'ai-sdot';
  const stxt = document.createElement('span');
  stxt.className = 'ai-stxt';
  sbar.append(sdot, stxt);

  // Welcome card (toggled without rebuilding stage)
  const welcome = document.createElement('div');
  welcome.id = 'ai-welcome';
  welcome.className = 'row set ai-welcome';
  const hdr = document.createElement('div');
  hdr.className = 'ai-welcome-hdr';
  const hb = document.createElement('b');
  hb.textContent = 'PILLVYN v4.2 Intelligence';
  const hsub = document.createElement('span');
  hsub.className = 'dim';
  hsub.textContent = 'All Languages & Mixed Speech · Chat = Text Only · Voice = Live Speech';
  hdr.append(hb, hsub);

  const chips = document.createElement('div');
  chips.className = 'ai-prompts';
  [
    'Check my RAM, CPU & battery',
    'سلام پیلوین! open Chrome و تایمر ۵ دقیقه بذار',
    'Generate a strong password & open Notes',
    'Switch theme to Holo Prism',
  ].forEach((prompt) => {
    const bt = document.createElement('button');
    bt.type = 'button';
    bt.className = 'ai-prompt';
    bt.dir = 'auto';
    bt.textContent = prompt;
    bt.addEventListener('click', () => sendText(prompt));
    chips.appendChild(bt);
  });
  welcome.append(hdr, chips);

  const feed = document.createElement('div');
  feed.id = 'ai-feed';
  feed.className = 'ai-feed';

  const live = document.createElement('div');
  live.id = 'ai-live-card';
  live.className = 'row set ai-msg bot streaming hidden';
  const liveTools = document.createElement('div');
  liveTools.id = 'ai-live-tools';
  liveTools.className = 'ai-tools';
  const liveBusy = document.createElement('div');
  liveBusy.id = 'ai-live-busy';
  liveBusy.className = 'ai-live-busy';
  liveBusy.innerHTML = '<span class="ai-dots"><i></i><i></i><i></i></span><span id="ai-live-busy-txt" class="dim"></span>';
  const liveTxt = document.createElement('div');
  liveTxt.id = 'ai-stream-txt';
  liveTxt.className = 'ai-msg-txt';
  liveTxt.dir = 'auto';
  const caret = document.createElement('span');
  caret.id = 'ai-live-caret';
  caret.className = 'ai-caret';
  live.append(liveTools, liveBusy, liveTxt, caret);

  stage.append(sbar, welcome, feed, live);
  stackList.appendChild(stage);

  patchPanel(true);
}

function patchPanel(forceScroll) {
  const pv = window.__pillvyn;
  if (!pv || !pv.st.stackOpen || pv.st.stackKind !== 'ai') return;
  const list = $('#stack-list');
  const stage = $('#ai-stage');
  if (!list || !stage) return;

  const nearBottom = forceScroll || (list.scrollHeight - list.scrollTop - list.clientHeight < 72);

  syncHeaderControls();
  patchStatusBar();

  const welcome = $('#ai-welcome');
  const hasMsgs = state.messages.length > 0 || !!state.streamingText || state.mode === 'thinking' || state.mode === 'transcribing';
  if (welcome) welcome.classList.toggle('hidden', hasMsgs);

  // Incremental diff of #ai-feed by stable data-mid (NEVER destroys existing message nodes or text selection!)
  const feed = $('#ai-feed');
  if (feed) {
    const existing = new Map();
    for (const child of [...feed.children]) {
      existing.set(child.dataset.mid, child);
    }
    const wantIds = new Set(state.messages.map((m) => String(m.id)));
    for (const [id, el] of existing) {
      if (!wantIds.has(id)) el.remove();
    }
    let lastAsstId = null;
    for (let i = state.messages.length - 1; i >= 0; i--) {
      if (state.messages[i].role === 'assistant') { lastAsstId = state.messages[i].id; break; }
    }
    state.messages.forEach((m) => {
      const sid = String(m.id);
      let el = existing.get(sid);
      if (!el) {
        el = createMessageEl(m, m.id === lastAsstId);
        feed.appendChild(el);
      } else {
        const retry = el.querySelector('.ai-retry-btn');
        if (retry && m.id !== lastAsstId) retry.remove();
      }
    });
  }

  // Live streaming / tool / thinking card (also stays visible while sentence 1 speaks mid-stream!)
  const live = $('#ai-live-card');
  if (live) {
    const showLive = state.mode === 'thinking' || state.mode === 'transcribing' || (state.mode === 'speaking' && !!state.streamingText);
    live.classList.toggle('hidden', !showLive);
    if (showLive) {
      const lt = $('#ai-live-tools');
      if (lt) {
        lt.textContent = '';
        for (const t of state.liveTools) {
          const sp = document.createElement('span');
          sp.className = 'ai-tool-chip' + (t.status === 'running' ? ' running' : '');
          sp.textContent = (t.status === 'running' ? '⚙ ' : '✓ ') + (t.badge || t.name);
          lt.appendChild(sp);
        }
        lt.classList.toggle('hidden', !state.liveTools.length);
      }
      const ltxt = $('#ai-stream-txt');
      const lbusy = $('#ai-live-busy');
      const lbusyTxt = $('#ai-live-busy-txt');
      const lcaret = $('#ai-live-caret');
      const hasStream = !!state.streamingText;
      if (ltxt) {
        ltxt.classList.toggle('hidden', !hasStream);
        if (hasStream) renderRichMarkdown(ltxt, state.streamingText);
      }
      if (lcaret) lcaret.classList.toggle('hidden', !hasStream);
      if (lbusy) {
        lbusy.classList.toggle('hidden', hasStream);
        if (!hasStream && lbusyTxt) {
          lbusyTxt.textContent = state.mode === 'transcribing'
            ? 'Recognizing speech…'
            : state.activeTool
              ? `Running ${state.activeTool}…`
              : 'Thinking with GapGPT Gemma 4…';
        }
      }
    }
  }

  if (nearBottom) {
    list.scrollTop = list.scrollHeight;
  }
}

function patchSettingsCard() {
  bindMeterEls();
  const card = $('#ai-engine-card');
  if (!card) return;
  const stt = state.status || {};
  const fullLocal = !!(stt.localReady || (stt.rnnoise && stt.silero && stt.whisperBin && stt.whisperModel));
  const badge = card.querySelector('.ai-state-pill');
  if (badge) {
    badge.className = 'ai-state-pill' + (fullLocal || stt.voiceReady ? ' ok' : '');
    badge.textContent = stt.installing || (state.install && !state.install.done)
      ? 'Installing…'
      : fullLocal ? 'Local + Cloud Ready'
      : stt.voiceReady ? 'Cloud Active'
      : 'Setup needed';
  }
  const pwrap = card.querySelector('.ai-prog-wrap');
  if (pwrap) {
    const showProg = !!(state.install && (!state.install.done || state.install.error));
    pwrap.classList.toggle('hidden', !showProg);
    if (showProg) {
      const plbl = pwrap.querySelector('.ai-prog-lbl');
      const fill = pwrap.querySelector('.ai-prog i');
      if (plbl) plbl.textContent = state.install.error ? 'Error: ' + state.install.error : `${state.install.step} (${state.install.pct || 0}%)`;
      if (fill) fill.style.width = clamp(state.install.pct || 0, 0, 100) + '%';
    }
  }
  const errEl = card.querySelector('.ai-err-inline');
  if (errEl) {
    const msg = state.dspError || state.micError || '';
    errEl.textContent = msg;
    errEl.classList.toggle('hidden', !msg);
  }
  scheduleMeterPaint();
}

function patchAllUi() {
  patchPanel(false);
  patchSettingsCard();
  const pv = window.__pillvyn;
  if (pv) pv.render();
}

// ------------------------------------------------------------ Public Control Actions
async function startListening() {
  stopAll();
  await refreshStatus();
  state.active = true;
  state.inSpeech = false;
  const pv = window.__pillvyn;
  if (pv) {
    pv.st.holdUntil = Date.now() + 20000;
    pv.render();
  }
  if (state.status.rnnoise && state.status.silero) {
    await ensureDsp();
  }
  const w = ensureWorker();
  if (w) w.postMessage({ type: 'reset' });
  setMode('listening', 'Listening… speak any language');
  if (pv) { pv.triggerSheen(); pv.chime('wake'); }
  armListenTimeout(10000);
}

function toggleMic() {
  if (state.mode === 'listening') {
    clearTimeout(state.listenTimeout);
    setMode(wantStandby() ? 'standby' : 'idle', 'Paused listening');
  } else {
    startListening();
  }
}

function openPanel(listenNow) {
  state.active = true;
  const pv = window.__pillvyn;
  if (pv) {
    pv.st.holdUntil = Date.now() + 24000;
    pv.setStack(true, 'ai');
    pv.render();
    if (!listenNow) {
      setTimeout(() => {
        const inp = $('#ai-input');
        if (inp && pv.st.stackOpen && pv.st.stackKind === 'ai' && pv.holdKeys) {
          pv.holdKeys(() => inp.focus());
        }
      }, 60);
    }
  }
  refreshStatus().then(() => {
    if (listenNow && state.status.voiceReady) startListening();
  });
}

function closeAll() {
  clearTimeout(state.listenTimeout);
  stopAll();
  state.active = false;
  state.streamingText = '';
  state.liveTools = [];
  setMode(wantStandby() ? 'standby' : 'idle', 'Say “Hello PILLVYN” or ask anything…');
  const pv = window.__pillvyn;
  if (pv) {
    if (pv.st.stackOpen && pv.st.stackKind === 'ai') pv.setStack(false);
    pv.render();
  }
}

function clearChat() {
  stopAll();
  state.messages = [];
  state.streamingText = '';
  state.liveTools = [];
  state.lastUserPrompt = '';
  window.pillvyn.aiClear();
  setPillText('Conversation cleared');
  patchPanel(false);
}

async function refreshStatus() {
  const s = await window.pillvyn.aiStatus();
  if (s && typeof s === 'object') {
    state.status = { ...state.status, ...s };
    if (wantStandby() && state.mode === 'idle') setMode('standby', state.pillText);
    else if (!wantStandby() && state.mode === 'standby') setMode('idle', state.pillText);
    patchAllUi();
  }
  return state.status;
}

async function install(modelId) {
  state.install = { step: 'Starting download…', pct: 2, done: false, error: null };
  patchAllUi();
  return window.pillvyn.aiInstall(modelId || state.status.modelId || 'small-q5');
}

// ------------------------------------------------------------ Wire Pill Controls & Backend Events
$('#ai-pill-mic').addEventListener('click', toggleMic);
$('#ai-pill-stop').addEventListener('click', stopAll);
$('#ai-pill-chat').addEventListener('click', () => {
  const pv = window.__pillvyn;
  if (!pv) return;
  pv.st.holdUntil = Date.now() + 20000;
  pv.setStack(!(pv.st.stackOpen && pv.st.stackKind === 'ai'), 'ai');
});
$('#ai-pill-close').addEventListener('click', closeAll);

window.pillvyn.onAiPcm((b64) => {
  if (state.mode !== 'listening' && state.mode !== 'standby') return;
  if (state.busy) return;
  const w = ensureWorker();
  if (w) w.postMessage({ type: 'pcm', b64 });
});

if (window.pillvyn.onAiLevel) {
  window.pillvyn.onAiLevel((ev) => {
    if (!ev || typeof ev.energy !== 'number') return;
    state.energy = state.energy * 0.5 + ev.energy * 0.5;
    state.vadProb = 0;
    scheduleMeterPaint();
  });
}

window.pillvyn.onAiMic((m) => {
  state.micActive = !!(m && m.active);
  state.micMissing = !!(m && m.missing);
  state.micError = (m && m.error) || '';
  if (state.micError && state.mode === 'listening') {
    setMode(wantStandby() ? 'standby' : 'idle', state.micError);
  }
  syncHeaderControls();
  patchStatusBar();
  patchSettingsCard();
});

window.pillvyn.onAiInstall((p) => {
  state.install = p;
  if (p && p.done) {
    refreshStatus();
  } else {
    patchStatusBar();
    patchSettingsCard();
  }
});

window.pillvyn.onAiStatus((s) => {
  if (s && typeof s === 'object') {
    state.status = { ...state.status, ...s };
    if (wantStandby() && state.mode === 'idle') setMode('standby', state.pillText);
    patchAllUi();
  }
});

window.pillvyn.onAiTool((t) => {
  if (!t || !t.name) return;
  if (t.status === 'running') {
    state.activeTool = t.name;
    state.liveTools.push({ name: t.name, badge: t.name, status: 'running' });
    if (state.mode === 'thinking') {
      setPillText('Running ' + t.name + '…');
      const lbl = $('#ai-pill-state');
      if (lbl) lbl.textContent = 'Action';
    }
    patchPanel(true);
  } else if (t.status === 'done') {
    const slot = [...state.liveTools].reverse().find((x) => x.name === t.name && x.status === 'running');
    if (slot) { slot.status = 'done'; if (t.badge) slot.badge = t.badge; }
    state.activeTool = '';
    patchPanel(false);
  }
});

window.pillvyn.onAiStream((ev) => {
  if (!ev || typeof ev.text !== 'string') return;
  if (state.mode !== 'thinking' && state.mode !== 'speaking') return;
  state.streamingText = ev.text;
  state.activeTool = '';
  // Real-time streaming voice: start speaking completed sentences immediately during voice calls!
  if (state.voiceTurnActive && streamVoice.active) {
    feedStreamVoiceDelta(ev.text);
  }
  if (!streamRaf) {
    streamRaf = requestAnimationFrame(() => {
      streamRaf = 0;
      const preview = state.streamingText.replace(/\s+/g, ' ').trim();
      if (preview) setPillText(preview);
      const lbl = $('#ai-pill-state');
      if (lbl && state.mode === 'thinking') lbl.textContent = 'Live';
      patchPanel(false);
    });
  }
});

window.pillvyn.onAiAction((act) => {
  const pv = window.__pillvyn;
  if (!pv || !act) return;
  if (act.type === 'set_timer') {
    const mins = clamp(Number(act.minutes) || 5, 0.5, 180);
    pv.timer.left = Math.round(mins * 60000);
    pv.timer.total = pv.timer.left;
    pv.timer.done = false;
    pv.timer.endAt = Date.now() + pv.timer.left;
    pv.timer.running = true;
    pv.tick();
    pv.render();
  } else if (act.type === 'control_timer') {
    if (act.action === 'pause' && pv.timer.running) {
      pv.timer.left = Math.max(0, pv.timer.endAt - Date.now());
      pv.timer.running = false;
    } else if (act.action === 'resume' && !pv.timer.running) {
      if (pv.timer.left <= 0) pv.timer.left = 25 * 60000;
      pv.timer.endAt = Date.now() + pv.timer.left;
      pv.timer.running = true;
    } else if (act.action === 'reset') {
      pv.timer.running = false;
      pv.timer.done = false;
      pv.timer.left = 25 * 60000;
      pv.timer.total = pv.timer.left;
    }
    pv.tick();
    pv.render();
  } else if (act.type === 'ui') {
    if (act.hudTitle && typeof pv.showHud === 'function') {
      pv.showHud('ai', act.hudTitle, act.hudText || '', 3000, 'pop');
    }
    if (act.settingsTab) {
      pv.st.settingsTab = act.settingsTab;
      pv.st.holdUntil = Date.now() + 12000;
      pv.setStack(true, 'settings');
    } else if (act.panel === 'close') {
      pv.setStack(false);
    } else if (act.panel === 'timer') {
      pv.st.manual = 'timer';
      pv.st.holdUntil = Date.now() + 10000;
      pv.render();
    } else if (act.panel) {
      const mapped = act.panel === 'inbox' ? 'notifs' : act.panel === 'shelf' ? 'files' : act.panel;
      pv.st.holdUntil = Date.now() + 12000;
      pv.setStack(true, mapped);
    }
  } else if (act.type === 'clear_notifs' && typeof pv.clearNotifs === 'function') {
    pv.clearNotifs();
  }
});

// Boot status sync (waits for settings load before arming mic so aiWakeWord=false is always respected!)
setTimeout(() => { refreshStatus(); }, 450);

window.pillvynAi = {
  state,
  refreshStatus,
  ensureDsp,
  install,
  openPanel,
  closeAll,
  startListening,
  toggleMic,
  sendText,
  cancelGeneration,
  stopAll,
  regenerateLast,
  speak,
  stopSpeaking,
  clearChat,
  mountPanel,
  patchPanel,
  patchSettingsCard,
  renderRichMarkdown,
  splitSentences,
  shouldSpeakReply,
  encodeWav16k,
  syncMicWant,
  syncStandby() {
    state.settingsReady = true;
    if (wantStandby() && state.mode === 'idle') setMode('standby', state.pillText);
    else if (!wantStandby() && state.mode === 'standby') setMode('idle', state.pillText);
    syncMicWant();
  },
};
})();
