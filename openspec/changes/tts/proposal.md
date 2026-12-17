## Why

Readers often want to listen to a book hands-free while resting their eyes, commuting, or doing chores, then seamlessly continue reading from the exact same sentence. Forzac has no built-in text-to-speech (`accessibility` explicitly treats reading aloud as a non-goal), and default Linux speech synthesis (`espeak-ng`) sounds robotic and carries a GPL-3.0 licence incompatible with keeping the binary under MPL-2.0.

We need a modular, 100% offline neural text-to-speech engine in `core/` that delivers natural-sounding narration for Russian and English books, keeps the reading position as a `Locator`, and reuses the same ONNX voice packs later on macOS and Android.

## What Changes

- **Modular TTS engine in `core/` (`core/src/tts.rs`):** splits reflowable books into sentences with exact `(Locator, Locator)` spans, skips inline footnote markers, briefly announces non-prose insertions (tables, code blocks, formulas, images), manages lookahead synthesis of the next sentence, and defines a backend-agnostic `TtsBackend` trait.
- **Offline ONNX Runtime backends (MPL-2.0 compatible):**
  - Russian (`ru`): `Silero v5_cis_base` (MIT) exported to ONNX + compact open-source Russian stress dictionary.
  - English (`en`): `Kokoro-82M` INT8 (Apache-2.0) in ONNX.
- **On-demand voice pack delivery:** voice packs are not bundled in the application binary; on first TTS activation for a book's language, the Linux shell asks confirmation in a compact dialog, then downloads the pack in the background (via `curl` with progress in the reading menu and SHA-256 verification) into `$XDG_DATA_HOME/forzac/voices/<lang>/` and notifies the reader once ready; manually placed local packs work completely offline.
- **Minimalist reader UX in `gtk/`:**
  - A round 48×48 Lucide headphones button (`icons::HEADPHONES`) in the reading menu's top bar (`bar-top`), immediately left of the Contents button and styled identically; clicking it starts narration immediately and closes the menu (or toggles pause/resume if already active).
  - Soft translucent theme-tinted highlight on the currently spoken sentence (slightly dimmer when paused); no floating playback bar over the page.
  - Compact TTS player row (prev/next sentence, play/pause, speed preset, stop) directly above the slider inside `bar-bottom` only while TTS is active (playing or paused).
  - "Read from here" action in the text selection bar (beside "Highlight · Copy") to start narration from a specific sentence; `r` / `🎧` starts from the page's top visible sentence.
  - Full keyboard control (`r` start/pause, `Esc` stop, `,`/`.` previous/next sentence, `<`/`>` speed presets).
  - Automatic page turns ("Slide") and scrolling ("Scroll") as narration advances; manual navigation immediately moves narration to the new position.
  - Listening time is recorded in `reading-log` / Reading Stats; display sleep is allowed while listening.

**New user-visible setting — playback speed preset (`0.8×`, `1.0×`, `1.25×`, `1.5×`, `2.0×`, default `1.0×`):** a single fixed speaking rate does not work across readers or genres (dense non-fiction vs light fiction, or experienced audiobook listeners who routinely listen at `1.25×–1.5×`). Presets are used rather than a continuous slider, matching Forzac's settings principle.

## Capabilities

### New Capabilities
- `tts`: offline neural text-to-speech narration for reflowable books, sentence-level highlighting, auto-turning, voice pack management, and playback controls.

### Modified Capabilities
- `reader-menu`: adds the headphones button beside Contents in `bar-top`, a compact TTS player row above the slider in `bar-bottom` while TTS is active, and background download progress in `bar-bottom` while fetching a voice pack (reflowable books only).
- `quotes` / `selection`: adds a "Read from here" action to the text selection bar beside "Highlight · Copy".
- `reading-log`: counts active TTS playback time toward daily reading time in Reading Stats.

## Impact

- `core/`: new `tts` module (`TtsEngine`, `TtsBackend`, sentence splitter with `Locator` ranges, voice manifest & SHA-256 verification, Russian stress dictionary lookup, ONNX Runtime `ort` backends for Silero `v5_cis_base` and Kokoro-82M), speed preset in `settings.rs`, localized labels/announcements in `i18n.rs`.
- `gtk/`: audio playback worker, sentence highlight drawing in `page_view.rs` and `scroll.rs`, keyboard bindings in `main.rs`, controls in `menu.rs`, on-demand `curl` voice pack downloader with progress UI, `reading-log` integration without holding the display-sleep inhibitor.

## Non-goals

- Cloud or remote HTTP TTS APIs (strictly offline only).
- PDF and fixed-layout picture books (`Book::pdf`, `Book::pictures`) in v1.
- macOS (`macos/`) and Android shell integrations in v1 (the `core/` architecture and ONNX voice packs are designed to be shared with them in follow-up changes).
- System/OS TTS backends (`AVSpeechSynthesizer`, `speech-dispatcher`) and GPL-3.0 `espeak-ng` linking.
- Voice cloning, custom SSML editing, or exporting full-book audiobook files (`.mp3`/`.m4b`).
