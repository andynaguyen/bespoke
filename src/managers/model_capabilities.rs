use serde::{Deserialize, Serialize};
use std::path::Path;

use super::gguf_meta::{self, GgufError, GgufMetadata, GgufValue};

/// Architecture strings transcribe-cpp can load — the `.name` of each arch under
/// its `src/arch/`, which is exactly the value stored in `general.architecture`.
/// Keep this in sync with transcribe-cpp; an arch absent here still parses, it's
/// just surfaced as [`Compatibility::MaybeIncompatible`] rather than promised.
pub const KNOWN_ARCHES: &[&str] = &[
    "whisper",
    "parakeet",
    "qwen3_asr",
    "voxtral",
    "voxtral_realtime",
    "cohere",
    "cohere_asr",
    "cohere_v2",
    "canary",
    "canary_qwen",
    "moonshine",
    "moonshine_streaming",
    "sensevoice",
    "gigaam",
    "granite",
    "granite_speech",
    "granite_nar",
    "granite_speech_nar",
    "funasr_nano",
    "medasr",
    "moss",
    "sortformer",
];

const KEY_ARCH: &str = "general.architecture";
const KEY_NAME: &str = "general.name";
const KEY_LANGUAGES: &str = "general.languages";
const KEY_CAP_STREAMING: &str = "stt.capability.streaming";
const KEY_CAP_TRANSLATE: &str = "stt.capability.translate";
const KEY_CAP_LANG_DETECT: &str = "stt.capability.lang_detect";
const PROBE_KEYS: &[&str] = &[
    KEY_ARCH,
    KEY_NAME,
    KEY_LANGUAGES,
    KEY_CAP_STREAMING,
    KEY_CAP_TRANSLATE,
    KEY_CAP_LANG_DETECT,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compatibility {
    Compatible,
    MaybeIncompatible,
    Unsupported,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CapabilityProbe {
    pub verdict: Compatibility,
    pub display_name: Option<String>,
    pub architecture: Option<String>,
    pub languages: Option<Vec<String>>,
    pub supports_streaming: Option<bool>,
    pub supports_translation: Option<bool>,
    pub supports_language_detect: Option<bool>,
}

impl CapabilityProbe {
    pub fn unsupported() -> Self {
        CapabilityProbe {
            verdict: Compatibility::Unsupported,
            ..Default::default()
        }
    }

    /// Streaming for the parakeet family is *inferred* by transcribe-cpp's
    /// native loader from encoder hparams rather than a flat bool, so when the
    /// explicit `stt.capability.streaming` key is absent we leave it `None`
    /// (unknown) and let post-load reconciliation settle it — we never guess.
    pub fn from_metadata(meta: &GgufMetadata) -> Self {
        let architecture = meta.get_str(KEY_ARCH).map(str::to_string);
        let verdict = match architecture.as_deref() {
            Some(arch) if KNOWN_ARCHES.contains(&arch) => Compatibility::Compatible,
            _ => Compatibility::MaybeIncompatible,
        };
        CapabilityProbe {
            verdict,
            display_name: meta.get_str(KEY_NAME).map(str::to_string),
            architecture,
            languages: meta.get_string_array(KEY_LANGUAGES),
            supports_streaming: meta.get_bool(KEY_CAP_STREAMING),
            supports_translation: meta.get_bool(KEY_CAP_TRANSLATE),
            supports_language_detect: meta.get_bool(KEY_CAP_LANG_DETECT),
        }
    }
}

pub trait CapabilityProber: Send + Sync {
    fn probe_file(&self, path: &Path) -> CapabilityProbe;
}

pub struct GgufHeaderProber;

impl CapabilityProber for GgufHeaderProber {
    fn probe_file(&self, path: &Path) -> CapabilityProbe {
        match read_header_while(path, |_, _| true) {
            Ok(meta) => CapabilityProbe::from_metadata(&meta),
            Err(_) => CapabilityProbe::unsupported(),
        }
    }
}

impl GgufHeaderProber {
    /// Like `probe_file`, but `None` for a file transcribe-cpp can't load. It stops reading at an
    /// architecture outside [`KNOWN_ARCHES`], because a chat model's header goes on to hold its
    /// tokenizer, about 7 MB.
    pub fn probe_compatible(&self, path: &Path) -> Option<CapabilityProbe> {
        let probe = CapabilityProbe::from_metadata(&read_loadable_header(path).ok()?);
        (probe.verdict == Compatibility::Compatible).then_some(probe)
    }
}

fn read_loadable_header(path: &Path) -> Result<GgufMetadata, GgufError> {
    read_header_while(path, |key, value| {
        key != KEY_ARCH
            || value
                .as_str()
                .is_some_and(|arch| KNOWN_ARCHES.contains(&arch))
    })
}

fn read_header_while(
    path: &Path,
    keep_going: impl Fn(&str, &GgufValue) -> bool,
) -> Result<GgufMetadata, GgufError> {
    // The KV metadata block precedes the tensor-info table. Shipping ASR models
    // place all of it well within the first 64 KiB, so that's the common-case
    // read. Older / community GGUFs may carry it deeper, so the loop grows the
    // prefix geometrically (jumping straight to the size the parser reports it
    // needs) up to a hard cap.
    const INITIAL_PREFIX: usize = 64 << 10;
    const MAX_PREFIX: usize = 16 << 20;

    fn read_prefix(path: &Path, size: usize) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let mut buf = vec![0u8; size];
        let mut filled = 0;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }

    let mut size = INITIAL_PREFIX;
    loop {
        let buf = read_prefix(path, size).map_err(|_| GgufError::Malformed("cannot read file"))?;
        let read_len = buf.len();
        match gguf_meta::parse_header_while(&buf, PROBE_KEYS, &keep_going) {
            Ok(meta) => return Ok(meta),
            Err(GgufError::Truncated { needed }) => {
                if read_len < size {
                    return Err(GgufError::Malformed("file shorter than its header"));
                }
                // Reading up to the cap can't help. A corrupt length asks for this much.
                if needed > MAX_PREFIX {
                    return Err(GgufError::Truncated { needed });
                }
                size = needed.max(size * 2).min(MAX_PREFIX);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::gguf_meta::test_support::{build_gguf, push_str};
    use super::*;
    use std::collections::HashMap;

    fn meta_with(kvs: Vec<(&str, GgufValue)>) -> GgufMetadata {
        let mut kv = HashMap::new();
        for (k, v) in kvs {
            kv.insert(k.to_string(), v);
        }
        GgufMetadata { kv }
    }

    #[test]
    fn known_arch_is_compatible_and_reads_caps() {
        let meta = meta_with(vec![
            ("general.architecture", GgufValue::String("parakeet".into())),
            (
                "general.name",
                GgufValue::String("Parakeet Unified EN 0.6B".into()),
            ),
            ("stt.capability.streaming", GgufValue::Bool(true)),
            (
                "general.languages",
                GgufValue::Array(vec![GgufValue::String("en".into())]),
            ),
        ]);
        let probe = CapabilityProbe::from_metadata(&meta);
        assert_eq!(probe.verdict, Compatibility::Compatible);
        assert_eq!(
            probe.display_name.as_deref(),
            Some("Parakeet Unified EN 0.6B")
        );
        assert_eq!(probe.architecture.as_deref(), Some("parakeet"));
        assert_eq!(probe.supports_streaming, Some(true));
        assert_eq!(probe.languages, Some(vec!["en".to_string()]));
        assert_eq!(probe.supports_translation, None);
    }

    #[test]
    fn reads_no_further_than_an_architecture_it_cant_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("llm.gguf");
        let mut data = build_gguf(&[(KEY_ARCH, GgufValue::String("llama".into()))]);
        data[16..24].copy_from_slice(&2u64.to_le_bytes());
        push_str(&mut data, "tokenizer.ggml.tokens");
        std::fs::write(&path, &data).unwrap();

        // The header ends inside the tokenizer, so only a reader that stopped before it succeeds.
        assert!(read_loadable_header(&path).is_ok());
        assert!(read_header_while(&path, |_, _| true).is_err());
        assert!(GgufHeaderProber.probe_compatible(&path).is_none());
    }

    /// Every truncation and every corrupt byte of headers in several key orders.
    #[test]
    fn probe_compatible_finds_what_probe_file_calls_compatible() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let found = |data: &[u8]| {
            std::fs::write(&path, data).unwrap();
            let full = GgufHeaderProber.probe_file(&path);
            let full = (full.verdict == Compatibility::Compatible).then_some(full);
            let quick = GgufHeaderProber.probe_compatible(&path);
            assert_eq!(format!("{quick:?}"), format!("{full:?}"), "{data:?}");
            quick.is_some()
        };

        let text = |s: &str| GgufValue::String(s.into());
        let rest = [
            (KEY_NAME, text("Model")),
            ("block_count", GgufValue::U32(32)),
            (
                KEY_LANGUAGES,
                GgufValue::Array(vec![text("en"), text("de")]),
            ),
            (KEY_CAP_STREAMING, GgufValue::Bool(true)),
        ];
        for (arch, loads) in [
            (Some(text("whisper")), true),
            (Some(text("llama")), false),
            (Some(GgufValue::U32(7)), false),
            (None, false),
        ] {
            for at in [0, 2, rest.len()] {
                let mut header = rest.to_vec();
                header.splice(at..at, arch.clone().map(|arch| (KEY_ARCH, arch)));
                for version in [2u32, 3] {
                    let mut data = build_gguf(&header);
                    data[4..8].copy_from_slice(&version.to_le_bytes());
                    assert_eq!(found(&data), loads);
                    for i in 0..data.len() {
                        assert!(!found(&data[..i]));
                        let mut corrupt = data.clone();
                        for byte in [0, 1, 0xff] {
                            corrupt[i] = byte;
                            found(&corrupt);
                        }
                    }
                }
            }
        }
        assert!(
            GgufHeaderProber
                .probe_compatible(&dir.path().join("missing"))
                .is_none()
        );
    }
}
