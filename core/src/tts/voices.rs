//! Voice pack manifest, local storage paths, and SHA-256 verification (`tts`).
//!
//! `core/` has no network code: it declares the known offline ONNX voice packs, resolves their local directories, and
//! verifies downloaded archives before unpacking. Shells perform the actual HTTP download (Linux via `curl`).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Which ONNX engine runs a voice pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceEngine {
    /// Silero `v5_cis_base` (MIT) + compact Russian stress dictionary.
    SileroV5Cis,
    /// Kokoro-82M INT8 (Apache-2.0) + permissive English lexicon.
    Kokoro82mInt8,
}

impl VoiceEngine {
    pub fn key(self) -> &'static str {
        match self {
            VoiceEngine::SileroV5Cis => "silero-v5-cis",
            VoiceEngine::Kokoro82mInt8 => "kokoro-82m-int8",
        }
    }
}

/// One file inside a downloadable voice pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceFile {
    pub name: &'static str,
    pub url: &'static str,
    /// Optional lowercase hex SHA-256; empty skips checksum verification.
    pub sha256: &'static str,
}

/// Metadata for one downloadable offline voice pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoicePack {
    /// Two-letter BCP 47 language code (`"ru"`, `"en"`).
    pub lang: &'static str,
    /// Stable pack identifier.
    pub id: &'static str,
    pub engine: VoiceEngine,
    /// English display name (translated via `i18n::tr`).
    pub name: &'static str,
    /// Approximate download size in megabytes, for the confirmation dialog.
    pub size_mb: u32,
    /// Direct files to download into `voices/<lang>/`.
    pub files: &'static [VoiceFile],
    /// Required files that must exist inside `voices/<lang>/` for the pack to be considered installed.
    pub required_files: &'static [&'static str],
}

/// Built-in v1 voice packs (100% MPL-2.0 compatible: MIT / Apache-2.0).
pub const VOICE_PACKS: &[VoicePack] = &[
    VoicePack {
        lang: "ru",
        id: "silero-v5-cis-ru",
        engine: VoiceEngine::SileroV5Cis,
        name: "Russian voice",
        size_mb: 65,
        files: &[],
        required_files: &["model.onnx"],
    },
    VoicePack {
        lang: "en",
        id: "kokoro-82m-int8-en",
        engine: VoiceEngine::Kokoro82mInt8,
        name: "English voice",
        size_mb: 90,
        files: &[
            VoiceFile {
                name: "model.int8.onnx",
                url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/onnx/model_quantized.onnx",
                sha256: "",
            },
            VoiceFile {
                name: "voices.bin",
                url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/af_heart.bin",
                sha256: "",
            },
            VoiceFile {
                name: "lexicon_en.bin",
                url: "https://raw.githubusercontent.com/hexgrad/misaki/main/misaki/data/us_gold.json",
                sha256: "",
            },
        ],
        required_files: &["model.int8.onnx", "voices.bin", "lexicon_en.bin"],
    },
];

/// Localized display name for a built-in voice pack.
pub fn voice_label(pack: &VoicePack) -> &'static str {
    match pack.lang {
        "ru" => crate::i18n::tr("Russian voice"),
        "en" => crate::i18n::tr("English voice"),
        _ => pack.name,
    }
}

/// Looks up the built-in voice pack for `lang` (e.g. `"ru"`, `"ru-RU"` -> `"ru"`).
pub fn pack_for(lang: &str) -> Option<&'static VoicePack> {
    let base = lang.split(['-', '_']).next().unwrap_or("").trim().to_ascii_lowercase();
    VOICE_PACKS.iter().find(|p| p.lang == base)
}

/// Directory holding a language's voice pack under `voices_root` (e.g. `$XDG_DATA_HOME/forzac/voices/<lang>`).
pub fn pack_dir(voices_root: &Path, lang: &str) -> PathBuf {
    let base = lang.split(['-', '_']).next().unwrap_or(lang).trim().to_ascii_lowercase();
    voices_root.join(base)
}

/// Whether all required files for `pack` exist in `pack_dir(voices_root, pack.lang)`.
pub fn is_installed(voices_root: &Path, pack: &VoicePack) -> bool {
    let dir = pack_dir(voices_root, pack.lang);
    pack.required_files.iter().all(|f| dir.join(f).is_file())
}

/// Computes lowercase hex SHA-256 of the file at `path`.
pub fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Verifies `archive` against `expected_sha256` (case-insensitive). Returns `Ok(false)` on mismatch.
pub fn verify_sha256(archive: &Path, expected_sha256: &str) -> io::Result<bool> {
    if expected_sha256.is_empty() {
        return Ok(false);
    }
    let actual = file_sha256(archive)?;
    Ok(actual.eq_ignore_ascii_case(expected_sha256.trim()))
}
