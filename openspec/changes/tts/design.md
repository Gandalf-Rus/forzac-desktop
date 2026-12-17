## Context

Forzac's core (`core/`) already holds the book model (`Book`, `Chapter`, `Block`, `Locator`), language detection (`Book::language`, Cyrillic/Latin fallback), clean text extraction (`Book::text`), and word bounding boxes (`ChapterLayout::words`) used by search and selection. The `accessibility` change explicitly marks reading aloud as a non-goal.

We want an offline, high-quality neural TTS system that:
- Keeps Forzac's binary under **MPL-2.0** (no GPL-3.0 `espeak-ng` linking, no CC BY-NC model weights).
- Runs fast on CPU (Raspberry Pi 5, Linux laptops, and later macOS and Android).
- Shares the same core logic and ONNX voice pack format across desktop and mobile.

## Goals / Non-Goals

**Goals:**
- Clean, modular `TtsEngine` + `TtsBackend` abstraction in `core/` completely decoupled from UI, audio devices, and networking.
- Natural-sounding offline Russian (`Silero v5_cis_base` MIT + open stress dictionary) and English (`Kokoro-82M` INT8 Apache-2.0) narration via ONNX Runtime (`ort`).
- On-demand voice pack download in `gtk/` (via `curl` + SHA-256 verification) and seamless offline use of locally placed packs.
- Minimalist GTK 4 integration: sentence highlight on the page, controls inside the reading menu (`Enter`), full keyboard control, auto-turn/scroll, manual jump takeover, reading-log time tracking, and display-sleep friendliness.

**Non-Goals:**
- Cloud/HTTP TTS APIs (100% offline synthesis only).
- PDF and fixed-layout picture books in v1.
- `macos/` and Android shell implementations in v1 (designed for easy follow-up, not built in this change).
- System OS TTS (`AVSpeechSynthesizer`, `speech-dispatcher`) or GPL-3.0 `espeak-ng`.
- Voice cloning or audio file export.

## Decisions

### 1. Model & Licence Selection (Evaluated by Listening & Licence Audit)

Several offline neural TTS candidates were evaluated for Russian (priority #1) and English (priority #2) on CPU:

| Candidate | Quality (RU) | Licence | Verdict |
|---|---|---|---|
| `vits-piper-ru_RU-*-medium` | Robotic / flat (rejected on listening test) | `espeak-ng` GPL-3.0; `ruslan` CC BY-NC-SA | Rejected |
| `supertonic-3-ru` (INT8) | Unnatural Russian prosody (rejected on listening test) | MIT + Open RAIL-M | Rejected |
| `matreek/matcha-tts-ru-100m` | Disappointing on listening test; 2–4 GB RAM | Permissive | Rejected |
| `Silero v4_ru` / `v5_ru` | Excellent natural Russian | **CC BY-NC** (non-commercial) | Rejected for bundling/distribution due to NC licence |
| **`Silero v5_cis_base` + open stress dict** | Natural Silero voice quality, 24 kHz, fast CPU | **MIT** (`LICENSE_CIS`) | **Selected for `ru`** |
| **`Kokoro-82M` INT8** | Studio-grade English, ~90 MB, fast CPU | **Apache-2.0** | **Selected for `en`** |

Using **ONNX Runtime (`ort` crate, MIT/Apache-2.0)** directly behind our own `TtsBackend` trait keeps the binary strictly MPL-2.0, avoids bundling PyTorch, and allows reusing the exact same `.onnx` voice packs on Android (`onnxruntime-android` or Rust JNI) and macOS later.

### 2. Core vs Shell Boundary & Future C ABI

| Component | Lives in | Responsibility |
|---|---|---|
| Sentence splitter & non-prose announcer | `core/src/tts/text.rs` | Walks `Book` from a starting `Locator`, emits `Utterance { start: Locator, end: Locator, text: String, lang: String }`. Strips `Style::NoteRef` and soft hyphens; collapses multi-row tables into a single localized announcement ("Table" / «Таблица»), likewise for `Kind::Code`, `Block::Formula`, and `Block::Image`. |
| Voice manifest & verification | `core/src/tts/voices.rs` | Defines known voice packs (`lang`, `id`, `engine`, `url`, `sha256`, `size_bytes`), resolves `$XDG_DATA_HOME/forzac/voices/<lang>/`, validates local pack integrity via `sha2` (already in `core/Cargo.toml`). Zero network code in `core/`. |
| Russian stress & text normalization | `core/src/tts/stress_ru.rs` | Expands basic numbers/abbreviations and inserts `+` stress marks for `Silero v5_cis_base` using an open-source stress dictionary packaged inside the `ru` voice pack (keeps the base binary small). |
| `TtsBackend` trait & ONNX engines | `core/src/tts/backend.rs`, `silero.rs`, `kokoro.rs` | `trait TtsBackend: Send { fn synthesize(&mut self, text: &str, speed: f32) -> Result<AudioBuffer>; }`. Behind an optional Cargo feature `tts-onnx` so `cargo test -p forzac-core` stays fast and dependency-light when testing text/queue logic, while `forzac-gtk` enables `tts-onnx`. |
| Playback queue & lookahead scheduler | `core/src/tts/mod.rs` | Pure state machine (`Stopped`, `Playing`, `Paused`) tracking current `Utterance`, speed preset (`0.8×`, `1.0×`, `1.25×`, `1.5×`, `2.0×`), and 1–2 sentence lookahead buffer. |
| Voice pack download | `gtk/` (later `macos/` via `URLSession`) | Prompts via compact confirmation dialog, then downloads pack archive via `curl` in the background (so reading continues uninterrupted), shows progress/Cancel in `bar-bottom`, asks `core/` to verify SHA-256 and unpack, and shows a "Voice ready" pill (matching the `← Back` pill). |
| Audio output & playback thread | `gtk/src/tts.rs` (via `cpal` / `rodio`) | Pulls `AudioBuffer` (f32 PCM + sample rate) from the synthesis worker, plays to the default audio device, notifies the GTK main loop on sentence boundaries (`glib::idle_add` / channel). Parks worker and closes audio stream on pause/stop (0% idle CPU). |
| Visual highlight, menu & selection | `gtk/src/icons.rs`, `menu.rs`, `page_view.rs`, `scroll.rs`, `selection.rs`, `main.rs` | Adds Lucide `HEADPHONES` (24×24, stroke 1.75) as a 48×48 `.bar-icon` left of Contents in `bar-top` (starts TTS & closes menu, or toggles pause/resume); shows compact player row (`⏮ ⏯ ⏭` · `1.0×` · `✕`) directly above the slider in `bar-bottom` only while Playing/Paused; adds "Read from here" to the selection bar; draws soft translucent theme-accent highlight over spoken sentence rects (dimmer while paused); turns page / scrolls automatically; cancels & restarts on manual navigation; records active playback seconds into `reading-log` without holding the Wayland idle inhibitor. |

**Future C ABI surface (`core/src/ffi.rs`, `macos/forzac.h` — not implemented in v1, kept minimal by design):**
- `forzac_tts_start(doc, locator, lang, voice_dir)` / `pause` / `resume` / `stop`
- `forzac_tts_step(doc, delta)` (previous/next sentence)
- `forzac_tts_set_speed(doc, preset_index)`
- `forzac_tts_next_chunk(doc, out_pcm, out_len, out_rate, out_start, out_end)` — returns PCM + `(Locator, Locator)` so macOS (`AVAudioEngine`) or Android (`AudioTrack`) only play PCM and highlight the returned `Locator` range.

### 3. Threading & Performance Budget

- **Synthesis worker thread** runs at lower scheduling priority (`nice`) with bounded ONNX intra-op threads (e.g. 2 threads on Pi 5) so GTK's compositor frame clock never drops frames at 120 Hz during automatic page turns.
- **Lookahead of 1 sentence** hides synthesis latency between consecutive sentences while keeping RAM bounded and cancellation instant (<100 ms when the user turns a page manually).
- **Pause / Stop** immediately drops queued PCM, stops/closes the audio sink, and parks the worker thread so idle CPU stays at 0 ticks in 10 s.

### 4. Voice Pack Layout

```text
$XDG_DATA_HOME/forzac/voices/
├── ru/
│   ├── manifest.json         # id, engine: "silero-v5-cis", version, sample_rate
│   ├── model.onnx            # exported Silero v5_cis_base ONNX components
│   └── stress_ru.bin         # compact open-source Russian stress dictionary
└── en/
    ├── manifest.json         # id, engine: "kokoro-82m-int8", version, sample_rate
    ├── model.int8.onnx       # Kokoro-82M INT8 ONNX
    ├── voices.bin            # speaker embeddings
    └── lexicon_en.bin        # MIT/Apache English G2P lexicon (no GPL espeak-ng)
```

## Risks / Trade-offs

- **Silero `v5_cis_base` ONNX export & stress quality:** `snakers4/silero-models` ships `.pt` (TorchScript), not official `.onnx`. We must validate the one-time export script (`silero-tts-onnx`) and stress dictionary accuracy on real Russian literature before finalizing the voice pack artifact.
- **Kokoro-82M English phonemization without GPL `espeak-ng`:** To stay strictly MPL-2.0, English G2P must use a permissive lexicon + rule fallback (e.g. CMUdict / Misaki permissive components) rather than linking `espeak-ng`; out-of-vocabulary words need a clean rule-based fallback.
- **ONNX Runtime shared library (`libonnxruntime.so`) packaging on Linux:** Similar to `libpdfium.so` in `scripts/pdfium.sh`, we will pin a matching `ort` crate version and `libonnxruntime.so` release for `x86_64` and `aarch64` (loaded dynamically so a missing library only disables TTS and never breaks book reading).
