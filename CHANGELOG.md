# Changelog

All notable changes to **PILLVYN** are documented here.

## [4.2.0] - 2026-11-30

### Added
- **Massive Multilingual Voice AI & Real-Time Streaming Speech Overhaul (`src-tauri/src/ai.rs`, `src-tauri/src/ai_mic.rs`, `ui/ai.js`, `ui/ai-worker.js`):**
  - **Strict Chat vs. Voice Mode Separation (`aiVoiceReply`):** Added configurable **Spoken Replies** mode (**`Voice Only`** [default] / `Always` / `Muted`) with automatic migration from v4.1 settings. Typing in chat is now **strictly text-only** (never auto-speaks aloud), while talking to PILLVYN by voice responds immediately with **natural live streaming speech** + text (and the manual **Speak** button on any reply remains available anytime). Voice-originated turns also display a subtle **`VOICE`** badge and pass live `inputMode` (`"voice"` vs. `"text"`) so Gemma 4 tailors spoken answers to crisp, natural conversational phrasing.
  - **4–7× Faster Cloud-First Hybrid Wake Word & All-Language STT:** Switched `"auto"` STT to **GapGPT Cloud Whisper (`gapgpt/whisper-1`) first** (~1.5–2.5 s across **99+ languages** and native mixed-language code-switching!) with transparent offline failover to local `whisper.cpp`, paired with Whisper near-silence hallucination filtering, a **more responsive `StandbyGate`** (`0.0045` noise floor, `560 ms` pre-roll), faster Silero VAD endpointing (`320 ms` standby / `480 ms` conversation), global wake-word greetings across **20+ languages** (`"Hello PILLVYN"`, `«سلام پیلوین»`, `Hola`, `Bonjour`, `Hallo`, `Merhaba`, `Привет`, `مرحباً`, `你好`, `こんにちは`, `안녕`…), and a warm crystalline wake chime (`chime('wake')`).
  - **True All-Language & Mixed-Language Parallel Edge Neural TTS:** Rebuilt `synthesize_tts` with accurate **Persian vs. Arabic vs. Urdu vs. 45+ Multilingual** script classification (`classify_arabic_script`), smart mixed-script sentence segmentation (`split_multilingual_runs` keeping numbers/punctuation anchored naturally), **parallel multi-run Edge Neural synthesis** (`std::thread::scope`), and ID3v2-stripped **gapless MP3 frame stitching** — so mixed Persian + English + global sentences (e.g. *«سلام! برنامه Visual Studio Code و فایل settings.json آماده است»*) speak flawlessly in ONE seamless audio stream without garbled pronunciation!
  - **Real-Time Sentence-1 Streaming Voice Pipeline:** During voice calls, completed sentences across all world script terminators (`. ! ? ؟ 。 ！ ？ । \n`) begin prefetching and playing aloud **while GapGPT Gemma 4 is still generating the rest of the reply**, without splitting filenames (`settings.json`) or code blocks, with instant barge-in cancellation.
- **Redesigned Bento Settings Studio (`ui/app.js`, `ui/style.css`):**
  - Rebuilt the inline Settings panel into a wider (`508 px`), macOS / VisionOS-inspired **Bento Studio** featuring unified glass surface cards (`.set-group`) with uppercase section headers & status pills, crisp `1 px` hairline dividers, pastel-tinted rounded-square icon badges (`.set-ic`), helpful one-line descriptions under controls, pill-capsule steppers (`.step-box`), a sleek arrow-free floating scrollbar, promoted **AI & Voice** tab, and a dedicated circular close (`×`) button — fully harmonized across all **12 Studio Themes** (dark & daylight).

### Fixed
- **Fixed `gapgpt/whisper-1` Bilingual Prompt Corruption (`src-tauri/src/ai.rs`):** Omitted the `prompt` form field on GapGPT's hosted Whisper endpoint (which caused upstream script-bias garbling on English/mixed speech), yielding **0.56–1.4s** accurate wake-word & command transcription across English, Persian, mixed FA+EN, and global languages.
- **Resilient Gemma 4 Inline Tool-Call Recovery (`src-tauri/src/ai.rs`, `src-tauri/src/ai_tools.rs`):** Added a live SSE control-token guard + automatic `<|tool_call>` fallback parser so even if GapGPT's upstream Gemma 4 proxy leaks raw inline tool-call tokens into text content, PILLVYN silently extracts, normalizes, and executes all requested tools without ever exposing raw control markup (plus automatic placeholder `C:\Users\User\...` path remapping to the real user profile).
- **Fixed Active Mic & Send Button Contrast on Animated Themes (`ui/style.css`):** Resolved a CSS specificity collision where `#island.sky .ib.small` and theme `.pillbtn` selectors overrode active `#ai-pill-mic` / `#ai-head-mic.live` / `#ai-head-send` styling on animated themes like **Holo Prism** and **Cyberpunk**.
- **Fixed Live Streaming Card Visibility During Mid-Stream Speech (`ui/ai.js`):** Kept `#ai-live-card` smoothly visible when Sentence 1 starts playing aloud (`mode === 'speaking'`) while Gemma 4 is still streaming subsequent sentences.

## [4.1.0] - 2026-11-28

### Added
- **Ground-Up Rebuilt & Fully Integrated AI Studio (`ui/ai.js`, `ui/ai-worker.js`, `src-tauri/src/ai.rs`):**
  - **Dedicated Off-Main-Thread DSP Web Worker (`ui/ai-worker.js`):** Moved Base64 PCM decoding, Software AGC, official Xiph **RNNoise WASM**, 48→16 kHz decimation, **ONNX Runtime Web + Silero VAD ONNX**, silence trimming, peak normalization, and WAV encoding completely off the UI thread using fixed circular typed-array ring buffers (zero `Array.splice` GC stutter, zero UI frame drops).
  - **Rust-Side Zero-Lag Standby Silence Gate (`src-tauri/src/ai_mic.rs`):** Added adaptive ambient noise-floor gating with a 520 ms pre-roll ring buffer directly in Rust WASAPI capture so wake-word standby emits **zero `ai-pcm` IPC packets** during room silence, plus lightweight 10 Hz `ai-level` meter telemetry only while **Settings → AI** is open.
  - **Incremental Zero-Rebuild AI Chat Interface:** Replaced full-stack DOM destruction with stable `data-mid` incremental diffing and `requestAnimationFrame`-coalesced streaming, keeping scroll position, hover states, text selection, and `#ai-input` focus intact across live tokens, tool badges, and mic status changes.
  - **Safe Rich Markdown Renderer:** Renders headings, **bold**, *italic*, inline code, fenced code blocks with language badges & 1-click Copy buttons, RTL/LTR auto-aligned bullet/numbered lists, and clickable `https://` links purely via safe DOM nodes (zero XSS), while cleanly stripping raw markdown symbols from the compact Dynamic Island pill preview.
  - **Instant Stop Generation & Regenerate (`ai_cancel`):** Added end-to-end request cancellation across WinHTTP SSE streaming (`net_http::post_sse`) and multi-round tool loops, a dynamic Send/Stop composer button, universal pill Stop control, and 1-click **Retry** on the latest assistant reply.
  - **Transactional History & Persistent WinHTTP Pooling:** Added atomic per-turn `HISTORY` commits + orphan-tool trimming so cancelled or failed multi-step tool turns never corrupt subsequent GapGPT calls, automatic non-streaming JSON fallback if a proxy buffers SSE, and a shared WinHTTP session (`OnceLock`) for TLS session resumption & HTTP/1.1 keep-alive.
- **Four New Studio Themes & 12-Theme (4×3) Gallery:**
  - Added **Cyberpunk** (`cyber` — midnight synthwave with electric cyan & hot-magenta plasma beams and neon rim glow), **Sakura Glass** (`sakura` — luminous blush rose-quartz daylight glass with drifting cherry-blossom petals), **Emerald Velvet** (`emerald` — botanical obsidian-jade with emerald/mint/champagne-gold ribbons), and **Holo Prism** (`prism` — liquid holographic titanium with live rainbow refraction & cursor lens sheen), plus cohesive graphite surfaces for **Venom**.
  - Unified AI user bubbles, composer send buttons, status strips, tool badges, tooltips, and Settings cards via live CSS theme tokens (`--c1` / `--c2` / `--c3`) across all **12 Studio Themes**.

### Fixed & Optimized
- **Eliminated Missing-Microphone Retry Flood (`src-tauri/src/ai_mic.rs`):** Added exponential backoff (`2s → 5s → 15s → 30s`) and error deduplication so unplugged or absent microphones log once and display a clean `"No mic detected — text chat ready"` chip instead of flooding `pillvyn.log` and rebuilding the UI every 2 seconds.
- **Zero-Idle-CPU Rendering & Reflow Elimination (`ui/app.js`, `ui/style.css`):**
  - Replaced continuous 70 ms `render()` polling with an event-driven deadline watcher and arithmetic `islandLeft()` caching (removing per-frame `getBoundingClientRect()` from cursor and canvas glass painters).
  - Made the canvas `requestAnimationFrame` loop sleep completely when tucked or idle on Obsidian (`0` idle repaints), throttled resting animated themes to ~26 fps (ramping to 60 fps on music/hover), switched `tick()` to cached DOM references with dirty checks (1000 ms idle / 250 ms timer running), and removed stacked nested `backdrop-filter` passes from list rows for silky Windows DWM compositing.
  - Added cached COM `VolMonitor` (`src-tauri/src/audio.rs`, `src-tauri/src/poll.rs`) eliminating repeated `CoCreateInstance` allocations on every 400 ms poll, and adaptive 32 ms far-idle cursor polling in `src-tauri/src/hit.rs`.
- **Fixed UI Interaction & State Bugs:** Fixed resting-pill click immediately collapsing when `st.hover` was not yet armed, fixed `#ai-live-card` remaining visible after a completed turn, fixed streaming pill text auto-widening without edge clipping, fixed `aiWakeWord: false` race on boot before settings load, and protected `#ai-key-input` from losing focus during background settings updates.

## [4.0.0] - 2026-11-24

### Added
- **GapGPT Gemma 4 26B-A4B Brain (`gapgpt-gemma-26b-a4b`) & Built-In Out-of-the-Box AI:**
  - Switched the default AI engine to **GapGPT** (`https://api.gapgpt.ir/v1`, model `gapgpt-gemma-26b-a4b` — Google Gemma 4 26B-A4B MoE) with a built-in shared GapGPT key so **every user who installs `PILLVYN-Setup.exe` gets AI active immediately on launch** with zero API key setup (plus optional custom GapGPT key override via Windows DPAPI and one-click Reset to Built-in in **Settings → AI**).
  - Implemented **Real-Time SSE Token & Parallel Tool-Call Streaming** in native WinHTTP (`src-tauri/src/net_http.rs::post_sse`, `src-tauri/src/ai.rs`), streaming replies word-by-word directly inside the Dynamic Island pill & chat bubble with `"reasoning_effort": "none"` in Fast mode (~4× faster responses!).
- **Deep Full-Program Dynamic Island Coordination (32 Structured Tools):**
  - Added 6 new Dynamic Island control tools alongside the 26 full-Windows automation tools: `control_pillvyn_ui` (open/close any island panel or Settings tab, flash HUD banners), `manage_settings` (read/change any PILLVYN setting by voice), `manage_shelf` (list/add/reveal/clear File Shelf items), `manage_notes` (pin/delete notes), `manage_notifications` (clear inbox alerts), and `generate_password` (cryptographic Vault generator with 30-second private clipboard).
  - Enriched live system context with real-time Dynamic Island telemetry (active theme, resting face, calendar mode, playing media, focus timer countdown, File Shelf items, recent notifications, notes count, network/VPN, and active foreground app), plus a one-click **Pin to Notes** action on every AI reply bubble.
- **Studio-Grade Voice Recognition, Speech & Dynamic Island AI UI:**
  - Added **Hybrid Voice Recognition (`Auto` / `Local` / `Cloud`)**: uses local pre-warmed `whisper.cpp` (`ggml-small-q5_1.bin` with `-ac 512`, `temperature_inc=0.0`, timestamps enabled for zero Persian truncation) when installed, and seamlessly falls back to **`gapgpt/whisper-1` Cloud STT** + pure-JS adaptive RMS fallback VAD on brand-new installations so voice works immediately from Minute 0.
  - Added client-side **Silence Trimming & Broadcast Peak Normalization (`-2.8 dBFS`)** before transcription and upgraded `match_wake_word` to collapse spelled-out letters (`"HELLO P I L L V Y N"`) alongside fuzzy Persian/English variants (`"Hello PILLVYN"` / `«سلام پیلوین»`).
  - Upgraded `clean_for_tts` with Persian technical symbol expansion (`%`, `GB`, `MB`, `°C`, `CPU`, `RAM`) and default lively `+8%` speech cadence for natural Persian & Multilingual English Edge Neural TTS.
  - Added a live **5-bar neural voice equalizer wave** in the AI pill view, a subtle pulsing **wake-ready aurora dot** on the resting pill, and live streaming caret feedback in Liquid Glass and Frosted Pearl.

## [3.4.0] - 2026-11-24

### Added
- **NVIDIA Nemotron 3 Ultra (Free) Brain & Ultra-Fast Inference:** Upgraded the default OpenRouter model to `nvidia/nemotron-3-ultra-550b-a55b:free` (with automatic `nvidia/nemotron-3.5-lightning:free` failover on upstream rate limits), adding a configurable **Response Speed** mode (`Fast` with `reasoning.effort = "none"` for ~1.4s live responses, or `Deep` with `reasoning.effort = "low"`) and automatic migration from v3.3.0 settings.
- **Full Windows System Agent (26 Structured Tools, `src-tauri/src/ai_tools.rs`):** Expanded PILLVYN AI into a complete Windows automation agent (toggleable via **Settings → AI → Full Windows system access**, default on):
  - **System & Shell:** `run_powershell` (UTF-8, 25s timeout, hidden window), `get_system_info` (RAM, CPU, battery, volume, active window), `set_brightness` (WMI display brightness), `power_control` (`lock`, `sleep`, `display_off`, `empty_recycle_bin`, `restart`, `shutdown`), and live `web_search`.
  - **Apps, Windows & Processes:** `launch_app` (smart aliases + Start Menu shortcut search + `ShellExecuteW`), `manage_window` (`list`, `focus`, `minimize`, `maximize`, `restore`, `close`), `list_processes`, `kill_process`, and `keyboard_action` (Unicode Persian/English typing & keyboard shortcuts).
  - **Filesystem:** `file_list`, `file_read`, `file_write`, and `file_search` with friendly Desktop/Documents/Downloads path resolution.
  - **Live Tool Telemetry:** Streams real-time tool execution updates (`Running run_powershell…`) directly on the Dynamic Island pill and chat stream, plus response latency badges.
- **Upgraded Bilingual Persian & English Voice Engine:**
  - **Whisper `small-q5` Default + Fast Greedy Decoding:** Upgraded the default local STT model to `ggml-small-q5_1.bin` (`244M` params, `190 MB`) with `--beam-size 1 --best-of 1 --no-fallback`, background `whisper-server.exe` pre-warming on startup, and selectable **Speech Language** (`Auto` / `فارسی` / `English`).
  - **Sentence-by-Sentence Streaming Edge TTS & Multilingual Neural Voices:** Switched default English voices to Microsoft `en-US-*MultilingualNeural` (`Ava`, `Andrew`, `Emma`, `Brian`) alongside Persian `fa-IR-DilaraNeural` / `fa-IR-FaridNeural`, added `clean_for_tts` (strips markdown, code blocks, URLs, and emojis before synthesis), and implemented concurrent sentence-by-sentence prefetching with automatic per-sentence Persian/English voice switching.
  - **Live Mic & Silero VAD Meter + Natural Follow-Up Listening:** Added real-time Mic (AGC + RNNoise) and Silero VAD speech meters in **Settings → AI**, plus a 7-second conversational follow-up listening window after spoken replies.

### Fixed
- **Wake Word (`"Hello PILLVYN"` / `«سلام پیلوین»`) Reliability:** Enabled hands-free wake-word standby by default (`aiWakeWord: true`), added software microphone Auto-Gain Control (AGC, up to `3.5×` with noise-floor guard) for quiet USB microphones, tuned Silero VAD onset (`0.40`), continuation (`0.24`), 512 ms pre-roll, and snappy endpointing (`448 ms` standby / `704 ms` conversation), and rebuilt `match_wake_word` with fuzzy phonetic + Levenshtein matching for split/misheard English & Persian variants and direct `"PILLVYN …"` / `"پیلوین …"` commands.

## [3.3.0] - 2026-11-24

### Added
- **PILLVYN Voice AI Assistant Pipeline (End-to-End Bilingual Persian & English):**
  - **Wake Word Detection (`"Hello PILLVYN"` / `«سلام پیلوین»`):** Hands-free wake-word activation with fuzzy phonetic matching and one-breath inline command extraction (e.g., `"Hello PILLVYN, set a 5 minute timer"`), alongside a dedicated global hotkey (`Ctrl+Alt+A`), toolbar button, and System Tray shortcut.
  - **Real-Time Neural Noise Removal (RNNoise):** Native Windows WASAPI 48 kHz microphone capture (`src-tauri/src/ai_mic.rs`) denoised frame-by-frame with official Xiph.org **RNNoise** WebAssembly (`480`-sample 10 ms frames) to strip fan noise, background hum, and microphone hiss.
  - **Neural Voice Activity Detection (Silero VAD ONNX):** Runs official **Silero VAD v5** (`silero_vad.onnx`) via single-threaded SIMD ONNX Runtime Web with stateful LSTM inference, 480 ms pre-roll buffering, and smart silence-based sentence endpointing so incomplete pauses mid-sentence are never sent prematurely.
  - **Local Speech-to-Text (`whisper.cpp`):** Managed local `whisper-server.exe` (`--language auto`, `--suppress-nst`, bilingual initial prompt) with hot-in-RAM multilingual `ggml-base.bin` / `ggml-small-q5_1.bin` models for fast automatic Persian and English recognition.
  - **Smart Brain (`OpenRouter` · `inclusionai/ling-3.2-flash:free`):** Native Windows WinHTTP OpenAI-compatible Chat Completions engine (`src-tauri/src/net_http.rs`, `src-tauri/src/ai.rs`) with DPAPI-encrypted API key storage, multi-turn memory, automatic `429`/`503` retry backoff, valid JSON output, and a multi-step **Function Calling / Tool Calling** loop controlling 12 live PILLVYN/Windows actions (timer, media, volume, mute, notes & reminders, clipboard read/write, theme switching, safe URL opening, screenshot, OCR, and Do Not Disturb).
  - **Neural Text-to-Speech (Microsoft Edge TTS):** Native WinHTTP WebSocket synthesis (`Sec-MS-GEC` SHA-256 protocol) generating MP3 speech in Persian (`fa-IR-DilaraNeural`, `fa-IR-FaridNeural`) and English (`en-US-AvaNeural`, `en-US-AndrewNeural`, `en-US-EmmaNeural`, `en-US-BrianNeural`) with auto-language voice selection, speed (`-50%` to `+100%`), volume (`0%` to `100%`), and echo-guarded playback.
- **Apple-Intelligence-Inspired AI Pill & Settings → AI Studio:** Added an animated energy-reactive AI orb view (`[data-view="ai"]`), inline bilingual conversation panel with tool-call badges, quick prompts, replay/copy controls, one-click local prerequisites downloader with live progress bar, and a 5th **AI** tab inside Settings Studio.

## [3.2.0] - 2026-11-23

### Added
- **Frosted Pearl Daylight Glass Theme (`frost`):** Bright translucent pearlescent glass-morphism with drifting pastel sky/lavender/rose caustics, cursor-reactive prism gleam, adaptive dark ink (`body.daylight`), and matching bright frosted dropdown stacks, tabs, switches, and tooltips.
- **Amber Horizon Theme (`solar`) & Rebuilt Sapphire Prism (`crystal`):** Added a warm obsidian-to-molten-gold solar dusk theme and upgraded Sapphire (`crystal`) into silky optical cobalt-indigo prism refraction waves, paired with cohesive atmospheric stack surfaces across **Aurora**, **Nebula**, **Sapphire**, and **Amber Horizon**.
- **Floating Micro-Tooltips (`#tip`):** Hovering toolbar icons displays sleek floating micro-tooltips with keyboard shortcut pills (such as `Ctrl+Alt+T` and `Ctrl+Alt+N`), hiding cleanly when stacks open or views change without affecting click-through hit-testing.
- **Direct Pill Interactions & Keyboard Escape:** Clicking the resting pill opens the toolbar immediately with a subtle sheen and wink; right-clicking anywhere on the island opens **Settings Studio** directly; pressing `Escape` dismisses open dropdown panels.
- **Draggable Volume Scrubber & Mute Toggle:** Upgraded the volume HUD with a dedicated mute button (`#v-mute`) and an interactive click/drag slider bar (`#v-bar` + `#v-knob`) alongside smooth scroll-wheel volume stepping.
- **Focus Timer Quick Presets, Wheel Adjust & Countdown Hairline:** Added one-click `5m`, `15m`, and `25m` preset chips, scroll-wheel minute adjustment directly on the timer readout, and a warm amber bottom countdown progress bar while running.
- **Album-Art Dynamic Glow Accent:** Samples loaded album covers on an offscreen probe to softly tint `#glow` and the track scrubber in **Liquid Glass** and **Obsidian** modes while keeping text crisp and readable.
- **Optional Micro-Acoustics (`sounds`):** Added subtle Web Audio chimes for incoming notifications, shelf drops, control interactions, and timer/reminder completion, toggleable in **Settings → Behavior**.
- **Live Top Screen Offset (`topOffset`):** Added a DPI-scaled `0–24px` vertical offset stepper (`step 2px`) in **Settings → Behavior** that repositions the island immediately without restarting.
- **Expanded System Tray Menu with Live Sync:** Added quick actions for **Open Settings…**, **What PILLVYN can do**, **Quick Note (`Ctrl+Alt+N`)**, and **Text Grab (`Ctrl+Alt+T`)**, and synchronized the tray's **Start with Windows** checkmark whenever toggled inside Settings Studio.

### Fixed
- **Daylight Class Coordination (`ui/app.js`, `ui/style.css`):** Centralized `syncDaylight()` and `syncSurfaceClasses()` so switching between `frost`, `cloud`, and `ice` never leaves stale light/dark styling or drops icon contrast on active buttons and toggles.
- **Zero-Bound Settings Stepper Handling (`ui/app.js`):** Replaced truthy fallback with `Number.isFinite` so `0px` values in `topOffset` render and step accurately with properly disabled boundary buttons.

## [3.1.0] - 2026-11-22

### Added
- **New Logo v2 Identity:** Updated master branding artwork (`docs/branding/pillvyn-logo.png`), multi-resolution Windows `.ico` (`16–256px`), system tray icon (`32x32`), UI emblem (`ui/icon.png`), and hero showcase (`docs/hero.jpg`), backed by a reproducible `scripts/generate-icons.ps1` pipeline.
- **Liquid Glass (Glass-Morphism) Theme (`glass`):** Signature translucent smoked-crystal default theme with frosted depth, optical specular top/bottom edge refraction, drifting pearlescent caustics, cursor-reactive rim glint, audio-reactive prismatic shimmer, and matching translucent frosted-glass dropdown stacks, settings tabs, and notification pills.
- **Aurora Theme (`aurora`):** Flowing Northern Lights emerald, cyan, and violet ribbon theme with starlight and audio-reactive intensity.
- **Categorized Settings Studio:** Rebuilt inline settings inside the island with four intuitive tabs (**Style**, **Behavior**, **Tools**, **About**), a visual 4×2 **Theme Gallery** with live pill previews, clean section headers, and a branded About card with quick tour, update check, and GitHub links.
- **Resting Logo Mode (`Logo`) & Shimmer Effects:** Added a third resting pill mode displaying the luminous PILLVYN v2 mark alongside live time (`Eyes`, `Clock`, `Logo`), plus toggleable glass shimmer sweeps (`shimmer`) on notifications, track changes, drops, and theme changes, and gradient audio visualizer bars.
- **Release Tooling & Project Hygiene:** Added `scripts/generate-icons.ps1`, `scripts/package.ps1`, `.editorconfig`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, expanded CI checks (UI JS syntax + packaged installer checksum verification), and unit tests in `src-tauri/src/settings.rs`.

### Fixed
- **Independent Global Hotkey Registration (`src-tauri/src/hit.rs`):** Decoupled `Ctrl+Alt+N` (quick note) and `Ctrl+Alt+T` (text grab) so a conflict on one shortcut never disables the other.
- **Settings Controls Consistency (`ui/app.js`):** Fixed rapid toggle clicks reading stale closure state, synchronized `notifSeconds` stepper range (`2–15s`) with backend bounds (`settings.rs`) with disabled boundary states, and hardened theme lookup against unknown keys.
- **Visualizer Debug Array Handling (`ui/app.js`):** Fixed `sampleLevels()` handling array spectrum inputs in `fakeLevels` without producing `NaN`.

## [3.0.0] - 2026-11-20

- Rebuilt PILLVYN on a lean single-pill Rust + Tauri 2 + Vanilla JS Dynamic Island architecture (`~3.3 MB` per-user NSIS installer, `~45 MB` live working set).
- Added Now Playing with scrubber & visualizer, animated themes, one-line notifications, smart copy, file shelf, clipboard history with pinned images, quick notes & reminders (`Ctrl+Alt+N`), offline English/Persian OCR (`Ctrl+Alt+T`), DPAPI password vault, and SHA-256 GitHub Releases self-updater.

## [2.0.0] - 2026-11-16

- Spring motion overhaul, SMS arrival ding audio + shimmer effect, toggleable contextual emojis across island and tray.

## [1.0.0 - 1.5.0] - 2026-11-14 to 2026-11-16

- Initial Windows Dynamic Island releases, Settings Studio, Windows Startup registration, and performance/size optimizations.
