## 1. Core: Text Extraction, State & Settings

- [x] 1.1 Add `tts_speed` preset (`0.8×`, `1.0×`, `1.25×`, `1.5×`, `2.0×`, default `1.0×`) to `core/src/settings.rs` with persistence and fallback — check: unit tests in `core/src/settings/tests.rs`
- [x] 1.2 Implement `core/src/tts/text.rs`: sentence splitter over `Book` chapters/blocks producing `Utterance { start: Locator, end: Locator, text, kind }`, stripping `Style::NoteRef` and soft hyphens, and emitting single localized announcements for tables, `Kind::Code`, formulas, and images — check: unit tests covering FB2/EPUB/Markdown blocks, abbreviations, Russian/English punctuation, and `Locator` round-trips
- [x] 1.3 Implement `core/src/tts/voices.rs`: voice pack manifest, local directory resolution (`voices/<lang>/`), SHA-256 verification, and localized strings in `core/src/i18n.rs` (EN & RU) — check: unit tests for valid, missing, and corrupted packs
- [x] 1.4 Implement `core/src/tts/mod.rs`: `TtsBackend` trait, playback state machine (`Stopped`/`Playing`/`Paused`), sentence navigation (`prev`/`next`), and 1-sentence lookahead queue with instant cancellation — check: unit tests with a mock `TtsBackend`

## 2. ONNX Backends & Voice Pack Tooling

- [ ] 2.1 Spike & document one-time ONNX export for `Silero v5_cis_base` (MIT) and build/package the compact open-source Russian stress dictionary (`stress_ru.bin`) — `scripts/export-silero-cis.py` added; awaiting live export & listening test on Russian literary paragraphs
- [x] 2.2 Implement `core/src/tts/stress_ru.rs` and `core/src/tts/silero.rs` (`SileroBackend` over `ort`, behind `tts-onnx` feature) — check: `clippy --features tts-onnx` and unit tests (`russian_stress_dictionary_rules_and_numbers`, `silero_tokenizer_and_speed_resampling`)
- [x] 2.3 Implement `core/src/tts/kokoro.rs` (`KokoroBackend` over `ort` for `Kokoro-82M` INT8 with permissive English G2P lexicon + rule fallback, no GPL `espeak-ng`) — check: `clippy --features tts-onnx` and unit tests (`kokoro_lexicon_ipa_tokens_and_style_vector`)
- [x] 2.4 Pin `libonnxruntime.so` download/packaging helper (`scripts/onnxruntime.sh`, following `scripts/pdfium.sh` pattern) with dynamic loading (`init_ort`) so missing ORT disables TTS cleanly without breaking reading — check: `clippy --features tts-onnx` and `cargo test -p forzac-core`

## 3. GTK 4 Shell (Linux)

- [x] 3.1 Implement `gtk/src/tts.rs`: native gapless `rodio::Sink` audio output with `NotifyOnStart` exact highlight sync, low-priority (`nice(10)`) synthesis thread, instant cancel/drain on stop or manual jump, clean thread parking & audio stream teardown on pause/stop — check: `clippy --workspace` clean
- [x] 3.2 Implement on-demand voice pack downloader in `gtk/`: compact confirmation dialog ("Download <lang> voice (~XX MB)?"), closing immediately to run `curl` in the background with progress/Cancel inside `bar-bottom`, SHA-256 verification via `core`, an unobtrusive "Voice ready" pill (matching `← Back` pill) on completion, and offline detection of manually placed `voices/<lang>/` packs — check: `clippy --workspace` and `i18n` test clean
- [x] 3.3 Draw soft translucent theme-accent highlight on the spoken sentence in `gtk/src/page_view.rs` ("Slide") and `gtk/src/scroll.rs` ("Scroll") using `ChapterLayout::words` rects (dimmer while paused, cleared on stop); auto-turn page / smooth-scroll when the spoken `Locator` leaves view, and update saved reading `Locator` — check: `clippy --workspace` clean
- [x] 3.4 Wire keyboard shortcuts (`r`, `Esc`, `,`, `.`, `<`, `>` in any keyboard layout) in `gtk/src/main.rs`; add Lucide `HEADPHONES` (`.bar-icon`, 48×48, left of Contents in `bar-top`, hidden on PDFs/picture books) and the compact player row (`⏮ ⏯ ⏭`, speed preset, `✕`) directly above the slider in `bar-bottom` (visible only when Playing/Paused) in `gtk/src/menu.rs` and `gtk/src/icons.rs`; add "Read from here" to the selection bar in `gtk/src/selection.rs`; handle manual page turn / jump takeover — check: `clippy --workspace` clean
- [x] 3.5 Integrate active TTS playback time into `reading-log` / Reading Stats while ensuring TTS does not hold the Wayland display-sleep inhibitor — check: `clippy --workspace` clean

## 4. Verification & Hardware Budgets

- [x] 4.1 Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test -p forzac-core` (all passed: 383 unit + 8 integration tests, 0 warnings)
- [ ] 4.2 Hardware verification on Raspberry Pi 5 (`scripts/pi-headless.sh` at 1920×1200, 120 Hz) and Linux desktop (`scripts/measure.sh`): verify time to first audio ≤ 800 ms (Pi 5) / ≤ 400 ms (x86_64), 0 missed frames during automatic page turns at 120 Hz, 0 CPU ticks in 10 s while stopped/paused, and capture screenshots of sentence highlight and reading menu in EN & RU
