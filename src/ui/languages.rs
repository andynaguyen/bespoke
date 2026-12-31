use gpui::SharedString;

use crate::i18n::t;
use crate::managers::model::{CHINESE_LANGUAGE_CODE, canonical_language_code};

const LANGUAGES: &[&str] = &[
    "auto", "en", "zh", "zh-Hans", "zh-Hant", "yue", "de", "es", "ru", "ko", "fr", "ja", "pt",
    "tr", "pl", "ca", "nl", "ar", "sv", "it", "id", "hi", "fi", "vi", "he", "uk", "el", "ms", "cs",
    "ro", "da", "hu", "ta", "no", "th", "ur", "hr", "bg", "lt", "la", "mi", "ml", "cy", "sk", "te",
    "fa", "lv", "bn", "sr", "az", "sl", "kn", "et", "mk", "br", "eu", "is", "ga", "hy", "ne", "mn",
    "bs", "kk", "sq", "sw", "gl", "mr", "pa", "si", "km", "sn", "yo", "so", "af", "oc", "ka", "be",
    "tg", "sd", "gu", "am", "yi", "lo", "uz", "fo", "ht", "ps", "tk", "nn", "mt", "sa", "lb", "my",
    "bo", "tl", "mg", "as", "tt", "haw", "ln", "ha", "ba", "jw", "su",
];

pub fn supports_language_code(supported: &[String], code: &str) -> bool {
    let wanted = canonical_language_code(code);
    supported
        .iter()
        .any(|s| canonical_language_code(s) == wanted)
}

pub fn unique_capability_languages(supported: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    supported
        .iter()
        .map(|s| canonical_language_code(s).to_string())
        .filter(|code| seen.insert(code.clone()))
        .collect()
}

pub fn language_name(code: &str) -> SharedString {
    t(&format!("languages.{code}"))
}

pub fn language_label(code: &str) -> Option<SharedString> {
    let find = |code: &str| LANGUAGES.iter().find(|c| **c == code);
    find(code)
        .or_else(|| find(canonical_language_code(code)))
        .map(|code| language_name(code))
}

pub fn selectable_languages() -> impl Iterator<Item = &'static str> {
    LANGUAGES
        .iter()
        .copied()
        .filter(|code| *code != CHINESE_LANGUAGE_CODE)
}

pub fn model_capability_languages() -> impl Iterator<Item = &'static str> {
    LANGUAGES
        .iter()
        .copied()
        .filter(|code| *code != "auto" && *code != "zh-Hans" && *code != "zh-Hant")
}
