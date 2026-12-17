# Spec Delta

## Purpose

Offline neural text-to-speech narration for reflowable books (FB2, FB3, EPUB, TXT, Markdown), keeping the reading position as a `Locator`, highlighting the spoken sentence on the page, and turning pages automatically without breaking Forzac's minimalism or performance budgets.

## ADDED Requirements

### Requirement: Supported books and language selection
Text-to-speech SHALL be available for reflowable books (FB2, FB3, EPUB, TXT, Markdown). It MUST NOT be offered on PDFs or fixed-layout picture books in v1. The voice language SHALL be chosen from `Book::language` (including the existing Cyrillic/Latin fallback). In v1, built-in offline voice packs SHALL cover Russian (`ru`: `Silero v5_cis_base`, MIT) and English (`en`: `Kokoro-82M` INT8, Apache-2.0). If a book's language has no available pack, starting TTS SHALL show a clear localized message instead of failing silently.

#### Scenario: Russian FB2 book
- **WHEN** the reader opens a Russian FB2 book and presses `r`
- **THEN** Forzac selects the `ru` voice pack (`Silero v5_cis_base`) and begins narration from the first sentence visible on the current page

#### Scenario: PDF book
- **WHEN** the reader has a PDF open and presses `r` or opens the reading menu (`Enter`)
- **THEN** TTS does not start and no TTS controls are shown in the reading menu

### Requirement: Sentence extraction and non-prose elements
The core SHALL extract narration units in reading order as sentences paired with exact `(Locator, Locator)` byte ranges in the book. It SHALL read prose blocks (body paragraphs, headings, subtitles, citations, epigraphs, verse, list items, text authors) and SHALL strip inline footnote markers (`Style::NoteRef`) and soft hyphens. When encountering non-prose blocks (tables, code blocks, display formulas, standalone images), TTS SHALL speak a short localized announcement ("Table", "Code", "Formula", "Image" / «Таблица», «Код», «Формула», «Иллюстрация») and continue to the next block.

#### Scenario: Footnote marker in a sentence
- **WHEN** a paragraph contains a superscript footnote marker `[1]` mid-sentence
- **THEN** TTS reads the sentence naturally without speaking "1" or "bracket one"

#### Scenario: Table or code block
- **WHEN** narration reaches a multi-row table or a `Kind::Code` block
- **THEN** TTS announces the block type once (e.g. "Table" / «Таблица») and advances directly to the block after it

### Requirement: Modular offline synthesis and voice pack delivery
Voice packs MUST NOT be bundled inside the Forzac binary or packages. On first TTS activation for a language whose pack is not present in `$XDG_DATA_HOME/forzac/voices/<lang>/`, the shell SHALL open a compact confirmation dialog naming the language and approximate download size with "Download" and "Cancel" actions. Confirming SHALL close the dialog immediately so the reader can continue reading while `curl` downloads the pack in the background, showing progress and a Cancel action inside the reading menu (`bar-bottom`). After verifying the SHA-256 checksum and unpacking, the shell SHALL notify the reader with an unobtrusive pill (matching the "← Back" pill style) that the voice is ready (clicking it or pressing `r` starts narration). A pack placed manually in `$XDG_DATA_HOME/forzac/voices/<lang>/` SHALL work completely offline without any network access. All synthesis MUST run 100% locally via ONNX Runtime without cloud APIs and without linking GPL-3.0 `espeak-ng`.

#### Scenario: First-time download
- **WHEN** the reader presses `r` (or clicks the headphones button) in an English EPUB and no `en` voice pack is installed
- **THEN** a compact dialog asks to download the `en` voice pack with its size; clicking "Download" closes the dialog so reading continues uninterrupted, shows progress in `bar-bottom` when the menu is open, verifies SHA-256 on completion, and shows a "Voice ready" pill

#### Scenario: Offline manual voice pack
- **WHEN** a valid `ru` voice pack is already present in `$XDG_DATA_HOME/forzac/voices/ru/` and the machine has no internet connection
- **THEN** pressing `r` starts Russian narration immediately with zero network requests

### Requirement: Playback controls, keyboard shortcuts, and reading menu
All TTS actions SHALL work from the keyboard in any keyboard layout:
- `r`: start narration from the current page's top visible sentence, or pause/resume if already active.
- `Esc`: stop narration and clear the spoken-sentence highlight (when no panel/menu is open).
- `,` and `.`: jump to the previous or next sentence while TTS is active (playing or paused).
- `<` and `>` (`Shift+,` and `Shift+.`): step playback speed down or up through the presets `0.8×`, `1.0×`, `1.25×`, `1.5×`, `2.0×` (default `1.0×`, remembered in settings).

In the reading menu (`Enter`) on reflowable books:
- The top bar (`bar-top`) SHALL include a 48×48 round `.bar-icon` button with a 24×24 Lucide headphones icon immediately to the left of the Contents button, styled identically to it. Clicking it when a voice pack is installed SHALL immediately start narration and close the menu (or toggle pause/resume if TTS is already active).
- When TTS is active (playing or paused), a compact player row (Previous sentence, Play/Pause, Next sentence, Speed preset, Stop) SHALL appear directly above the book slider inside `bar-bottom`. When TTS is stopped, this row SHALL be hidden.
- The text selection bar (mouse selection or Vim visual mode `v`) SHALL include a "Read from here" action beside "Highlight · Copy" that dismisses the selection and starts narration from the selected sentence.

No floating toolbar SHALL appear over the reading page while TTS is active.

#### Scenario: Headphones button in the reading menu
- **WHEN** the reader opens the menu (`Enter`) on an FB2 book with a voice pack installed and clicks the headphones icon next to Contents
- **THEN** the menu closes and narration begins immediately from the page's top visible sentence

#### Scenario: Clean page during playback
- **WHEN** TTS is actively reading a page
- **THEN** the page shows only the text and a soft translucent highlight on the currently spoken sentence, with no overlay buttons or floating bar

#### Scenario: Start from a specific sentence
- **WHEN** the reader selects a word in the middle of the page and chooses "Read from here"
- **THEN** the selection clears and narration starts from the sentence containing that word

#### Scenario: Adjusting speed from the keyboard
- **WHEN** the reader presses `>` while TTS is playing at `1.0×`
- **THEN** playback speed changes to `1.25×` (applied immediately to the next/current chunk) and is persisted in settings

### Requirement: Highlighting, auto-turn, and manual navigation
While TTS is active, the currently spoken sentence SHALL be highlighted on the page with a soft translucent theme-accent tint (distinct from quote highlights) using its `(Locator, Locator)` span mapped through `ChapterLayout::words`. While paused, the highlight SHALL remain visible in a slightly dimmer tint to mark the paused position; stopping TTS SHALL clear it. When narration moves to a sentence outside the currently visible page ("Slide") or viewport ("Scroll"), the reader SHALL automatically turn the page or scroll smoothly to keep the spoken sentence visible, and SHALL update the saved reading `Locator`. If the reader manually turns a page, scrolls to a new position, or jumps via contents, search, bookmark, or link while TTS is playing, TTS SHALL cancel queued audio from the old location and immediately continue reading from the first sentence at the new position.

#### Scenario: Automatic page turn
- **WHEN** TTS finishes the last sentence on page 14 in "Slide" mode
- **THEN** the page turns smoothly to page 15, highlights the first sentence of page 15, and continues speaking without a gap

#### Scenario: Manual page turn during playback
- **WHEN** the reader presses `Space` to advance to the next page while TTS is playing
- **THEN** the current utterance stops within 100 ms and narration resumes from the first sentence on the new page

### Requirement: Reading stats, display sleep, and performance budgets
Active TTS playback time SHALL be recorded in `reading-log` and reflected in Reading Stats. TTS playback MUST NOT hold the display-sleep inhibitor on its own, allowing the screen to turn off while listening.

Performance requirements:
- **Time to first audio:** ≤ 800 ms on Raspberry Pi 5 (and ≤ 400 ms on modern x86_64/Apple Silicon) after pressing `r` with a loaded voice pack.
- **Seamless sentence transitions:** next-sentence lookahead synthesis SHALL produce 0 audible gaps between consecutive sentences when CPU RTF < 0.8.
- **Animation smoothness:** 0 missed frames at 120 Hz on Raspberry Pi 5 during automatic page turns while background synthesis runs on a lower-priority worker thread.
- **Idle CPU:** 0% CPU usage and 0 frames drawn by TTS when stopped or paused (worker thread parked, audio stream closed/paused).

#### Scenario: Screen turns off while listening
- **WHEN** TTS plays continuously for more than 10 minutes with no keyboard or pointer input
- **THEN** the system is permitted to turn off the display while audio playback continues uninterrupted

#### Scenario: Paused or stopped idle state
- **WHEN** the reader presses `Esc` to stop TTS
- **THEN** the audio stream closes, the synthesis worker parks, and idle CPU usage returns to 0 ticks in 10 s
