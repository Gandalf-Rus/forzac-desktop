---
description: Project rules, architecture invariants, commands, and OpenSpec workflow for Forzac for desktop.
---

# AGENTS.md

Forzac for desktop: an offline FB2/FB3/EPUB/TXT/Markdown reader with book-quality typesetting (and PDF as on paper) for Linux (Omarchy first, Raspberry Pi 5) and macOS. Open source (MPL-2.0), free with one unobtrusive "support" link. The sibling of Forzac for Android; separate code, shared principles.

**Language rule:** Everything in this repository is written in English — code, comments, docs, commit messages, and OpenSpec artefacts. Talk to the user in their language.

## Product Principles

- **Few settings, great defaults.** Presets instead of sliders; a new setting needs a strong reason why a good default is not enough.
- **Keyboard first.** Every action has a key (Vim keys, arrows, space); the mouse is secondary. Keys work in any keyboard layout.
- **Two page modes only:** "Slide" (paged; two-page spread in wide windows) and "Scroll" (continuous column).
- **PDF as on paper:** without themes (see change `pdf`).
- **Typography of a good printed book:** hyphenation, justification, Knuth–Plass line breaking, widow/orphan control.
- **Smoothness over features:** no missed frames inside an animation at 120 Hz; nothing drawn while idle.

## Architecture

See [docs/adr/0001-stack.md](docs/adr/0001-stack.md).

- `core/` (`forzac-core`, Rust `rlib` + `staticlib`): book model, parsers (FB2, FB3, EPUB, TXT, Markdown), hyphenation, text shaping (`harfrust` over bundled OFL fonts), Knuth–Plass line breaking, pagination, math/tables/images, library/sync/reading-log/stats/MOBI export. Emits pages as positioned glyph runs.
- `gtk/` (`forzac-gtk`, Rust + GTK 4.14+): Linux shell; draws runs as `GskTextNode`s, renders PDF via `pdfium-render`, handles input and animations on the compositor frame clock.
- `macos/` (Swift 6 + AppKit): macOS shell over the hand-written C ABI (`core/src/ffi.rs`, `macos/forzac.h`); draws with Core Text and animates with Core Animation.
- `assets/`: bundled OFL fonts (PT Serif, Literata, Source Serif 4, PT Sans, PT Mono, STIX Two Math) and hyphenation patterns (`hyph-utf8`) with licences.
- `data/`, `packaging/aur/`, `ci/`, `scripts/`: desktop integration, AUR/Debian/macOS packaging, Docker test environments, and hardware measurement scripts.

### Invariants

- The reading position is a `Locator` (chapter, block, offset), never a page number.
- `core/` has no UI or platform code and is tested on its own (`cargo test -p forzac-core`).
- Shells rasterise **exactly** the font files the core shaped with (GTK: fontconfig with only bundled files; macOS: `CGFont` from the core's bytes).
- Theme change is a redraw only; font, size, spacing, alignment, and margins re-typeset and keep the `Locator`.
- Books are never committed; test books live outside the repository.

## Code Standards & Checks

- Rust edition `2024`, toolchain `stable` (`rust-toolchain.toml`).
- Formatting (`rustfmt.toml`): `max_width = 140`, `use_small_heuristics = "Max"`.
- CI checks (must pass before pushing):
  ```bash
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings      # needs GTK 4 dev files; on macOS: -p forzac-core
  cargo test -p forzac-core
  ```
- Optional corpus test (never commit books):
  ```bash
  FORZAC_CORPUS=~/Books cargo test -p forzac-core --test corpus
  ```

## Common Commands

```bash
cargo run --release -p forzac-gtk -- book.fb2.zip          # Linux; PDF needs FORZAC_PDFIUM=$(scripts/pdfium.sh)/lib/libpdfium.so
macos/build.sh                                             # macOS: macos/build/Forzac and Forzac.app (ad-hoc signed)
scripts/package-macos.sh X.Y.Z                             # macOS DMG + .sha256
cargo run --release -p forzac-core --example bench -- book.fb2.zip
cargo run --release -p forzac-core --example mobi -- book.fb2.zip out.mobi   # --kindle sends it
scripts/measure.sh book.fb2.zip                            # Linux desktop or Mac measurements
scripts/pi-headless.sh target/release/forzac book.fb2.zip  # headless GPU measurements on Raspberry Pi 5
scripts/package-linux.sh forzac-X.Y.Z-linux-ARCH           # Linux release archive
scripts/package-deb.sh X.Y.Z                               # Raspberry Pi OS .deb
scripts/icons.py                                           # icons from ../forzac's vector icon (needs rsvg-convert)
PI=user@host scripts/pi-dev.sh book.fb2.zip [flags]        # cross-build aarch64 and run on Pi 5
PI=user@host scripts/pi-vnc.sh                             # view Pi desktop from macOS
```

GTK shell measurement flags: `--measure`, `--png out.png`, `--turns N`, `--chapter N`.

## Process: OpenSpec

Every noticeable feature is an OpenSpec change in `openspec/changes/<name>/` (`proposal -> specs -> design -> tasks`), implemented from its task list and archived when done. Small fixes go without a change. Order of work: [docs/roadmap.md](docs/roadmap.md).

OpenSpec artifact rules (`openspec/config.yaml`):
- **proposal:** If adding a user-visible setting, explain why a good default is not enough; state explicit "Non-goals" when scope could plausibly grow.
- **specs:** Keep structural headings and `SHALL`/`MUST` keywords in English; state performance requirements measurably (ms to first page, missed frames at refresh rate, CPU while idle); specify exact keys for keyboard behaviour.
- **design:** State which side each piece lives on (`core` vs shell) and what crosses the C ABI.
- **tasks:** End with hardware verification (Pi 5, Omarchy, macOS) using `scripts/measure.sh` or `scripts/pi-headless.sh` output and screenshots.

Available OpenSpec skills in `.agents/skills/`:
- `openspec-explore` — explore ideas/problems and inspect codebase/specs (no code edits).
- `openspec-propose` — scaffold a new change and create `proposal.md`, delta `specs/`, `design.md`, and `tasks.md` (planning only).
- `openspec-update-change` — revise and reconcile existing planning artifacts (no code edits).
- `openspec-apply-change` — implement tasks from an active OpenSpec change.
- `openspec-sync-specs` — merge delta specs from a change into `openspec/specs/`.
- `openspec-archive-change` — finalize and archive a completed change.

## Working Rules

- **Think before coding.** State assumptions; if something is unclear, ask; if there are several interpretations, show them.
- **Simplicity first.** The least code that solves the task; no speculative flexibility; no settings nobody asked for.
- **Surgical changes.** Touch only what the task needs; match the surrounding style; remove only what your change made unused.
- **Goal-driven.** Define how success is verified: a failing test for a bug, a measurement for performance, a screenshot for UI. Performance and UI are verified on hardware (Pi 5 and M1 MacBook Pro), not in containers.
