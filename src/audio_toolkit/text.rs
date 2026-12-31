use std::ops::Range;

use natural::phonetics::soundex;
use regex::Regex;
use strsim::levenshtein;

/// Letters and digits, lowercased: how the dictionary compares spellings.
pub fn build_match_key(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Splits a possessive or plural s from a word: `Karat's,` is `Karat` and `'s`. The ending is
/// empty without one, and neither part has the punctuation around the word.
pub fn split_s_ending(word: &str) -> (&str, &str) {
    let word = trim_punctuation(word);
    let stem = word
        .strip_suffix(['s', 'S'])
        .map(|stem| stem.trim_end_matches(['\'', '’']))
        .filter(|stem| !stem.is_empty())
        .unwrap_or(word);
    word.split_at(stem.len())
}

struct CustomWordMatchKey {
    word_index: usize,
    letters: u64,
    key: String,
}

fn build_custom_word_match_keys(word: &str, word_index: usize) -> Vec<CustomWordMatchKey> {
    let primary_key = build_match_key(word);
    let mut keys = Vec::with_capacity(2);

    if is_supported_fuzzy_key(&primary_key) {
        keys.push(CustomWordMatchKey {
            word_index,
            letters: letter_set(&primary_key),
            key: primary_key.clone(),
        });
    }

    if word.contains('&') {
        let expanded_key = build_match_key(&word.replace('&', " and "));
        if is_supported_fuzzy_key(&expanded_key) && expanded_key != primary_key {
            keys.push(CustomWordMatchKey {
                word_index,
                letters: letter_set(&expanded_key),
                key: expanded_key,
            });
        }
    }

    keys
}

fn is_supported_fuzzy_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric())
}

fn supports_soundex(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic())
}

/// The characters in an ASCII key, one bit each. A few digits share a bit with a letter, which
/// only makes `fewest_edits` lower.
fn letter_set(key: &str) -> u64 {
    key.bytes().fold(0, |set, c| set | 1 << (c % 64))
}

/// A lower bound on the edit distance between two keys. One edit adds or removes a character, or
/// swaps one, so it settles at most one letter that only one of the keys has.
fn fewest_edits(len_diff: usize, a: u64, b: u64) -> usize {
    let only_a = (a & !b).count_ones();
    let only_b = (b & !a).count_ones();
    len_diff.max(only_a.max(only_b) as usize)
}

fn find_best_match<'a>(
    candidate: &str,
    custom_words: &'a [String],
    custom_word_match_keys: &[CustomWordMatchKey],
    threshold: f64,
) -> Option<(&'a String, f64)> {
    if !is_supported_fuzzy_key(candidate) || candidate.len() > 50 {
        return None;
    }

    let letters = letter_set(candidate);
    let mut best_match: Option<&String> = None;
    let mut best_score = f64::MAX;

    for custom_word_key in custom_word_match_keys {
        let key = &custom_word_key.key;
        let len_diff = candidate.len().abs_diff(key.len());
        let max_len = candidate.len().max(key.len()) as f64;
        let max_allowed_diff = (max_len * 0.25).max(2.0);
        if len_diff as f64 > max_allowed_diff {
            continue;
        }

        let combined_score = |levenshtein_dist: usize, phonetic_match: bool| {
            let levenshtein_score = levenshtein_dist as f64 / max_len;
            if phonetic_match {
                levenshtein_score * 0.3
            } else {
                levenshtein_score
            }
        };
        let wins = |score: f64| score < threshold && score < best_score;

        // Soundex keeps the first letter, so only keys that start alike can sound alike. Most keys
        // lose on the best score they could have, before the slow edit distance and slower Soundex.
        let same_start = candidate.as_bytes()[0] == key.as_bytes()[0];
        let fewest = fewest_edits(len_diff, letters, custom_word_key.letters);
        if !wins(combined_score(fewest, same_start)) {
            continue;
        }
        let levenshtein_dist = levenshtein(candidate, key);
        if !wins(combined_score(levenshtein_dist, same_start)) {
            continue;
        }

        let phonetic_match = same_start
            && supports_soundex(candidate)
            && supports_soundex(key)
            && soundex(candidate, key);
        let score = combined_score(levenshtein_dist, phonetic_match);
        if wins(score) {
            best_match = Some(&custom_words[custom_word_key.word_index]);
            best_score = score;
        }
    }

    best_match.map(|m| (m, best_score))
}

pub fn apply_custom_words(text: &str, custom_words: &[String], threshold: f64) -> String {
    apply_custom_words_with_fixes(text, custom_words, threshold).0
}

/// A change the dictionary made to a transcript: the words the model heard, and what Bespoke
/// wrote in their place. Both leave out punctuation at their ends.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fix {
    pub heard: String,
    pub written: String,
    /// A replacement's trigger fired, rather than a word's spelling.
    pub replacement: bool,
}

fn trim_punctuation(text: &str) -> &str {
    text.trim_matches(|c: char| !c.is_alphanumeric())
}

/// `apply_custom_words`, and the fixes it made, in order.
pub fn apply_custom_words_with_fixes(
    text: &str,
    custom_words: &[String],
    threshold: f64,
) -> (String, Vec<Fix>) {
    if custom_words.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut fixes = Vec::new();
    let mut out = Vec::new();
    for span in custom_word_spans(&words, custom_words, threshold) {
        let heard = words[span.start..span.start + span.len].join(" ");
        if heard != span.text {
            fixes.push(Fix {
                heard: trim_punctuation(&heard).to_string(),
                written: trim_punctuation(&span.text).to_string(),
                replacement: false,
            });
        }
        out.push(span.text);
    }
    (out.join(" "), fixes)
}

/// A word or segment with its start and end in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedText {
    pub t0: u64,
    pub t1: u64,
    pub text: String,
}

/// `apply_custom_words` over words that carry times. A dictionary entry that replaces several
/// heard words becomes one word, from the first one's start to the last one's end.
pub fn apply_custom_words_to_timed(
    words: &[TimedText],
    custom_words: &[String],
    threshold: f64,
) -> Vec<TimedText> {
    if custom_words.is_empty() {
        return words.to_vec();
    }
    let texts: Vec<&str> = words.iter().map(|word| word.text.trim()).collect();
    custom_word_spans(&texts, custom_words, threshold)
        .into_iter()
        .map(|span| TimedText {
            t0: words[span.start].t0,
            t1: words[span.start + span.len - 1].t1,
            text: span.text,
        })
        .collect()
}

fn every_word_fits(parts: &[String], entry: &String, score: f64, threshold: f64) -> bool {
    let Some((last, head)) = parts.split_last().filter(|(_, head)| !head.is_empty()) else {
        return true;
    };
    if score == 0. {
        return true;
    }
    let keys = build_custom_word_match_keys(entry, 0);
    let score_of = |key: &str| {
        find_best_match(key, std::slice::from_ref(entry), &keys, threshold).map(|m| m.1)
    };

    let closer_without_a_word = (0..head.len()).any(|skip| {
        let rest = [&parts[..skip], &parts[skip + 1..]].concat().concat();
        score_of(&rest).is_some_and(|rest| rest <= score)
    });
    if closer_without_a_word {
        return false;
    }

    let head = head.concat();
    let head_matches_alone = score_of(&head).is_some();
    keys.iter().any(|entry| {
        (0..=entry.key.len())
            .rev()
            .map(|at| entry.key.split_at(at))
            .min_by_key(|(start, tail)| {
                let misheard = levenshtein(&head, start);
                (misheard + levenshtein(last, tail), misheard)
            })
            .is_some_and(|(_, tail)| spells_tail(last, tail, head_matches_alone, threshold))
    })
}

fn spells_tail(word: &str, tail: &str, head_matches_alone: bool, threshold: f64) -> bool {
    if word.is_empty() || tail.is_empty() {
        return false;
    }
    if word == tail || is_letter_name(word, tail) {
        return true;
    }
    let too_short_to_mishear = tail.len() == 1;
    if too_short_to_mishear
        || FUNCTION_WORDS.contains(&word)
        || !supports_soundex(word)
        || !supports_soundex(tail)
    {
        return false;
    }
    let distance = levenshtein(word, tail) as f64 / word.len().max(tail.len()) as f64;
    if distance < threshold {
        return true;
    }
    let (word, tail) = (word.replace("ph", "f"), tail.replace("ph", "f"));
    if head_matches_alone {
        soundex(&word, &tail)
    } else {
        // Soundex never encodes the first letter, so the added one lets "sell" match "cel".
        distance <= 0.5 || soundex(&format!("a{word}"), &format!("a{tail}"))
    }
}

fn is_letter_name(word: &str, letter: &str) -> bool {
    word.strip_prefix('e') == Some(letter)
}

const FUNCTION_WORDS: &[&str] = &[
    "a", "about", "after", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "but",
    "by", "can", "did", "do", "does", "down", "for", "from", "get", "go", "got", "had", "has",
    "have", "he", "her", "here", "him", "his", "how", "i", "if", "in", "into", "is", "it", "its",
    "just", "let", "may", "me", "my", "no", "not", "now", "of", "off", "on", "or", "our", "out",
    "over", "she", "so", "some", "than", "that", "the", "their", "them", "then", "there", "they",
    "this", "to", "too", "up", "us", "was", "we", "were", "what", "when", "where", "who", "why",
    "will", "with", "you", "your",
];

const CONTRACTION_STEMS: &[&str] = &[
    "he", "here", "how", "it", "let", "she", "that", "there", "what", "when", "where", "who", "why",
];

struct WordSpan {
    start: usize,
    len: usize,
    text: String,
}

fn custom_word_spans(words: &[&str], custom_words: &[String], threshold: f64) -> Vec<WordSpan> {
    let custom_word_match_keys: Vec<CustomWordMatchKey> = custom_words
        .iter()
        .enumerate()
        .flat_map(|(index, word)| build_custom_word_match_keys(word, index))
        .collect();
    let word_keys: Vec<String> = words.iter().map(|word| build_match_key(word)).collect();

    let mut result = Vec::new();
    let mut i = 0;

    while i < words.len() {
        let mut best_match: Option<(usize, &String, f64, &str)> = None;

        for n in (1..=3).rev() {
            if i + n > words.len() {
                continue;
            }

            let ngram_words = &words[i..i + n];
            if ngram_words[..n.saturating_sub(1)]
                .iter()
                .any(|word| !extract_punctuation(word).1.is_empty())
            {
                continue;
            }
            let find = |last: &str| {
                let mut parts = word_keys[i..i + n].to_vec();
                parts[n - 1] = build_match_key(last);
                let (entry, score) = find_best_match(
                    &parts.concat(),
                    custom_words,
                    &custom_word_match_keys,
                    threshold,
                )?;
                every_word_fits(&parts, entry, score, threshold).then_some((entry, score))
            };
            let whole = find(ngram_words[n - 1]);
            let (stem, s_ending) = split_s_ending(ngram_words[n - 1]);
            let contraction = n == 1 && CONTRACTION_STEMS.contains(&build_match_key(stem).as_str());
            let possessive = s_ending.len() > 1 && !contraction;
            let maybe_plural = s_ending.len() == 1 && stem.len() > 1 && !stem.ends_with(['s', 'S']);
            let takes_plural_s = |entry: &str| !build_match_key(entry).ends_with(['s', 'x', 'z']);
            let stemmed = if possessive {
                find(stem)
            } else if maybe_plural && whole.is_some() {
                find(stem).filter(|(entry, _)| takes_plural_s(entry))
            } else {
                None
            };
            let is_exact = |score: f64| score == 0.;
            let (found, ending) = match (whole, stemmed) {
                (Some(whole), Some(stemmed)) if is_exact(whole.1) || whole.1 < stemmed.1 => {
                    (Some(whole), "")
                }
                (_, Some(stemmed)) => (Some(stemmed), s_ending),
                (whole, None) => (whole, ""),
            };

            if let Some((replacement, score)) = found {
                let is_better = best_match
                    .as_ref()
                    .is_none_or(|(_, _, best_score, _)| score < *best_score);
                if is_better {
                    best_match = Some((n, replacement, score, ending));
                }
            }
        }

        if let Some((n, replacement, _, ending)) = best_match {
            let ngram_words = &words[i..i + n];
            let (prefix, _) = extract_punctuation(ngram_words[0]);
            let (_, suffix) = extract_punctuation(ngram_words[n - 1]);

            let cased_like = if n == 1 && !ending.is_empty() {
                split_s_ending(ngram_words[0]).0
            } else {
                ngram_words[0]
            };
            let corrected = preserve_case_pattern(cased_like, replacement);

            result.push(WordSpan {
                start: i,
                len: n,
                text: format!("{prefix}{corrected}{ending}{suffix}"),
            });
            i += n;
        } else {
            result.push(WordSpan {
                start: i,
                len: 1,
                text: words[i].to_string(),
            });
            i += 1;
        }
    }

    result
}

fn preserve_case_pattern(original: &str, replacement: &str) -> String {
    if original.chars().all(|c| c.is_uppercase()) {
        replacement.to_uppercase()
    } else if original.chars().next().is_some_and(|c| c.is_uppercase()) {
        let mut chars: Vec<char> = replacement.chars().collect();
        if let Some(first_char) = chars.get_mut(0) {
            *first_char = first_char.to_uppercase().next().unwrap_or(*first_char);
        }
        chars.into_iter().collect()
    } else {
        replacement.to_string()
    }
}

fn extract_punctuation(word: &str) -> (&str, &str) {
    let prefix_end = word
        .char_indices()
        .find(|(_, c)| c.is_alphanumeric())
        .map(|(index, _)| index)
        .unwrap_or(word.len());
    let suffix_start = word
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_alphanumeric())
        .map(|(index, c)| index + c.len_utf8())
        .unwrap_or(0);

    let prefix = if prefix_end > 0 {
        &word[..prefix_end]
    } else {
        ""
    };

    let suffix = if suffix_start < word.len() {
        &word[suffix_start..]
    } else {
        ""
    };

    (prefix, suffix)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputLanguageEvidence {
    UserSelected(String),
    ModelConstrained(String),
    ModelDetected(String),
    TextDetected(String),
    TranslatedToEnglish,
    Unknown,
}

impl OutputLanguageEvidence {
    fn language(&self) -> Option<&str> {
        match self {
            Self::UserSelected(language)
            | Self::ModelConstrained(language)
            | Self::ModelDetected(language)
            | Self::TextDetected(language) => Some(language),
            Self::TranslatedToEnglish => Some("en"),
            Self::Unknown => None,
        }
    }
}

const UNIVERSAL_FILLER_WORDS: &[&str] = &[
    "uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм", "ммм",
];

fn gated_filler_words_for_language(lang: &str) -> &'static [&'static str] {
    let base_lang = lang.split(&['-', '_'][..]).next().unwrap_or(lang);

    match base_lang {
        "en" => &["um", "ah", "eh", "ha"],
        "de" => &["äh", "ähm"],
        "fr" => &["euh"],
        _ => &[],
    }
}

fn collapse_stutters(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return text.to_string();
    }

    let mut result: Vec<&str> = Vec::new();
    let mut i = 0;

    while i < words.len() {
        let word = words[i];
        let word_lower = word.to_lowercase();

        if word_lower.chars().all(|c| c.is_alphabetic()) {
            let mut count = 1;
            while i + count < words.len() && words[i + count].to_lowercase() == word_lower {
                count += 1;
            }

            if count >= 3 {
                result.push(word);
                i += count;
            } else {
                result.push(word);
                i += 1;
            }
        } else {
            result.push(word);
            i += 1;
        }
    }

    result.join(" ")
}

pub fn remove_filler_words(
    text: &str,
    language: &OutputLanguageEvidence,
    custom_filler_words: &Option<Vec<String>>,
    enabled: bool,
) -> String {
    if !enabled {
        return text.to_string();
    }

    let patterns: Vec<Regex> = match custom_filler_words {
        Some(words) => words
            .iter()
            .filter_map(|word| Regex::new(&format!(r"(?i)\b{}\b[,.]?", regex::escape(word))).ok())
            .collect(),
        None => UNIVERSAL_FILLER_WORDS
            .iter()
            .chain(
                language
                    .language()
                    .map(gated_filler_words_for_language)
                    .unwrap_or_default(),
            )
            .map(|word| Regex::new(&format!(r"(?i)\b{}\b[,.]?", regex::escape(word))).unwrap())
            .collect(),
    };

    let mut filtered = text.to_string();
    for pattern in &patterns {
        filtered = pattern.replace_all(&filtered, "").to_string();
    }

    filtered
}

pub fn normalize_transcription_output(text: &str) -> String {
    collapse_stutters(text).trim().to_string()
}

fn keyword_match_keys(keyword: &str) -> Option<Vec<String>> {
    let keys: Vec<String> = keyword.split_whitespace().map(build_match_key).collect();
    (!keys.is_empty() && !keys.iter().any(String::is_empty)).then_some(keys)
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn strip_trailing_keyword(text: &str, keyword: &str) -> Option<String> {
    let keyword_keys = keyword_match_keys(keyword)?;

    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < keyword_keys.len() {
        return None;
    }
    let tail = &tokens[tokens.len() - keyword_keys.len()..];
    if tail
        .iter()
        .zip(&keyword_keys)
        .any(|(token, key)| build_match_key(token) != *key)
    {
        return None;
    }

    let keyword_start = tail[0].as_ptr() as usize - text.as_ptr() as usize;
    let rest = text[..keyword_start]
        .trim_end()
        .trim_end_matches([
            ',', ';', ':', '-', '\u{2013}', '\u{2014}', '\u{3001}', '\u{FF0C}',
        ])
        .trim_end();
    Some(rest.to_string())
}

pub fn scrub_before_keyword(text: &str, keyword: &str) -> Option<String> {
    let keyword_keys = keyword_match_keys(keyword)?;

    let tokens: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = tokens.iter().map(|token| build_match_key(token)).collect();
    let start = keys
        .windows(keyword_keys.len())
        .rposition(|window| window == keyword_keys.as_slice())?;

    let last = tokens[start + keyword_keys.len() - 1];
    let keyword_end = last.as_ptr() as usize - text.as_ptr() as usize + last.len();
    let rest = text[keyword_end..].trim_start_matches(|c: char| {
        c.is_whitespace()
            || ".,;:!?-\u{2013}\u{2014}\u{3001}\u{3002}\u{FF0C}\u{FF01}\u{FF1F}".contains(c)
    });

    Some(capitalize_first(rest))
}

const ABBREVIATIONS_THAT_NEVER_END_A_SENTENCE: &[&str] =
    &["dr", "mr", "mrs", "ms", "prof", "vs", "eg", "ie"];

fn ends_sentence(token: &str) -> bool {
    token
        .trim_end_matches(['"', '\'', ')', '\u{201D}', '\u{2019}'])
        .ends_with([
            '.', '!', '?', '\u{2026}', '\u{3002}', '\u{FF01}', '\u{FF1F}',
        ])
        && !ABBREVIATIONS_THAT_NEVER_END_A_SENTENCE.contains(&build_match_key(token).as_str())
}

fn has_boundary_on_both_sides(tokens: &[&str], start: usize, end: usize) -> bool {
    let is_break = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
    let before = start == 0
        || is_break(tokens[start - 1].chars().last())
        || is_break(tokens[start].chars().next());
    let after = end == tokens.len()
        || is_break(tokens[end - 1].chars().last())
        || is_break(tokens[end].chars().next());
    before && after
}

pub fn scratch_before_keyword(text: &str, keyword: &str) -> Option<String> {
    let keyword_keys = keyword_match_keys(keyword)?;
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = tokens.iter().map(|token| build_match_key(token)).collect();

    let mut kept: Vec<String> = Vec::with_capacity(tokens.len());
    let mut matched = false;
    let mut after_keyword = false;
    let mut index = 0;
    while index < tokens.len() {
        let end = index + keyword_keys.len();
        if end <= tokens.len()
            && keys[index..end] == keyword_keys[..]
            && has_boundary_on_both_sides(&tokens, index, end)
        {
            while kept
                .last()
                .is_some_and(|token| build_match_key(token).is_empty())
            {
                kept.pop();
            }
            kept.pop();
            while kept.last().is_some_and(|token| !ends_sentence(token)) {
                kept.pop();
            }
            matched = true;
            after_keyword = true;
            index = end;
        } else if after_keyword && keys[index].is_empty() {
            index += 1;
        } else if after_keyword {
            kept.push(capitalize_first(tokens[index]));
            after_keyword = false;
            index += 1;
        } else {
            kept.push(tokens[index].to_string());
            index += 1;
        }
    }

    matched.then(|| kept.join(" "))
}

fn snippet_triggers<'a>(
    snippets: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(Vec<String>, &'a str)> {
    snippets
        .into_iter()
        .map(|(trigger, expansion)| {
            let keys: Vec<String> = trigger.split_whitespace().map(build_match_key).collect();
            (keys, expansion)
        })
        .filter(|(keys, _)| !keys.is_empty() && keys.iter().all(|key| !key.is_empty()))
        .collect()
}

struct Splice<'a> {
    heard: Range<usize>,
    expansion: &'a str,
}

fn find_splices<'a>(text: &str, triggers: &[(Vec<String>, &'a str)]) -> Vec<Splice<'a>> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = tokens.iter().map(|token| build_match_key(token)).collect();
    let offset = |token: &str| token.as_ptr() as usize - text.as_ptr() as usize;

    let mut splices = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let longest = triggers
            .iter()
            .filter(|(trigger, _)| keys.get(i..i + trigger.len()) == Some(trigger.as_slice()))
            .min_by_key(|(trigger, _)| std::cmp::Reverse(trigger.len()));
        let Some((trigger, expansion)) = longest else {
            i += 1;
            continue;
        };
        let first = tokens[i];
        let last = tokens[i + trigger.len() - 1];
        let lead_end = first.find(char::is_alphanumeric).unwrap_or(0);
        let trail_start = last
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_alphanumeric())
            .map_or(last.len(), |(index, c)| index + c.len_utf8());
        splices.push(Splice {
            heard: offset(first) + lead_end..offset(last) + trail_start,
            expansion,
        });
        i += trigger.len();
    }
    splices
}

fn apply_splices(text: &str, range: Range<usize>, splices: &[Splice]) -> String {
    let mut out = String::with_capacity(range.len());
    let mut copied = range.start;
    for splice in splices
        .iter()
        .filter(|s| range.start <= s.heard.start && s.heard.end <= range.end)
    {
        out.push_str(&text[copied..splice.heard.start]);
        out.push_str(splice.expansion);
        copied = splice.heard.end;
    }
    out.push_str(&text[copied..range.end]);
    out
}

/// `expand_snippets` over words that carry times. It matches the words as one text, so a timed
/// word that holds several words, like a dictionary word with a space, still matches. Words that
/// an expanded trigger touches become one word, from the first one's start to the last one's end.
pub fn expand_snippets_in_timed<'a>(
    words: &[TimedText],
    snippets: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<TimedText> {
    let triggers = snippet_triggers(snippets);
    if triggers.is_empty() {
        return words.to_vec();
    }
    let mut text = String::new();
    let mut ranges: Vec<Range<usize>> = Vec::with_capacity(words.len());
    for word in words {
        if !text.is_empty() {
            text.push(' ');
        }
        let start = text.len();
        text.push_str(word.text.trim());
        ranges.push(start..text.len());
    }
    let splices = find_splices(&text, &triggers);

    let mut out = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let last = last_covered_word(&ranges, &splices, i);
        let range = ranges[i].start..ranges[last].end;
        let touched = splices
            .iter()
            .any(|s| range.start <= s.heard.start && s.heard.end <= range.end);
        out.push(if touched {
            TimedText {
                t0: words[i].t0,
                t1: words[last].t1,
                text: apply_splices(&text, range, &splices),
            }
        } else {
            words[i].clone()
        });
        i = last + 1;
    }
    out
}

fn last_covered_word(words: &[Range<usize>], splices: &[Splice], first: usize) -> usize {
    let mut last = first;
    while splices
        .iter()
        .any(|s| s.heard.start < words[last].end && words[last].end < s.heard.end)
    {
        last += 1;
    }
    last
}

pub fn expand_snippets<'a>(
    text: &str,
    snippets: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    expand_snippets_with_fixes(text, snippets).0
}

/// `expand_snippets`, and the triggers it expanded, in order.
pub fn expand_snippets_with_fixes<'a>(
    text: &str,
    snippets: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> (String, Vec<Fix>) {
    let splices = find_splices(text, &snippet_triggers(snippets));
    let fixes = splices
        .iter()
        .map(|splice| Fix {
            heard: text[splice.heard.clone()].to_string(),
            written: splice.expansion.to_string(),
            replacement: true,
        })
        .collect();
    (apply_splices(text, 0..text.len(), &splices), fixes)
}

#[cfg(test)]
mod matcher_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_words_report_what_they_heard_and_wrote() {
        let words = ["IntraFi".to_string(), "Karat".to_string()];
        let (text, fixes) =
            apply_custom_words_with_fixes("ping karet's team about intra fi.", &words, 0.18);
        assert_eq!(text, "ping Karat's team about IntraFi.");
        assert_eq!(
            fixes,
            [
                Fix {
                    heard: "karet's".into(),
                    written: "Karat's".into(),
                    replacement: false,
                },
                Fix {
                    heard: "intra fi".into(),
                    written: "IntraFi".into(),
                    replacement: false,
                },
            ]
        );
    }

    #[test]
    fn expand_snippets_reports_the_trigger_it_heard() {
        let (text, fixes) =
            expand_snippets_with_fixes("Send it to My Email.", [("my email", "a@example.com")]);
        assert_eq!(text, "Send it to a@example.com.");
        assert_eq!(
            fixes,
            [Fix {
                heard: "My Email".into(),
                written: "a@example.com".into(),
                replacement: true,
            }]
        );
    }

    #[test]
    fn expand_snippets_in_timed_spans_the_trigger_words() {
        let word = |t0, t1, text: &str| TimedText {
            t0,
            t1,
            text: text.into(),
        };
        let words = [
            word(0, 100, "Carrot"),
            word(100, 200, "pays"),
            word(200, 300, "Henry"),
            word(300, 400, "K."),
        ];
        let snippets = [("carrot", "Karat"), ("henry k", "Henrique")];
        assert_eq!(
            expand_snippets_in_timed(&words, snippets),
            [
                word(0, 100, "Karat"),
                word(100, 200, "pays"),
                word(200, 400, "Henrique."),
            ]
        );
    }

    #[test]
    fn expand_snippets_in_timed_matches_inside_a_word_with_spaces() {
        let word = |t0, t1, text: &str| TimedText {
            t0,
            t1,
            text: text.into(),
        };
        let words = [word(0, 200, "MacBook Pro"), word(200, 300, "model,")];
        assert_eq!(
            expand_snippets_in_timed(&words, [("macbook pro model", "the laptop")]),
            [word(0, 300, "the laptop,")]
        );
        assert_eq!(
            expand_snippets_in_timed(&words, [("pro", "Max")]),
            [word(0, 200, "MacBook Max"), word(200, 300, "model,")]
        );
    }

    #[test]
    fn expand_snippets_matches_whole_words_and_the_longest_trigger() {
        let snippets = [
            ("my email", "short"),
            ("my email address", "andy@example.com"),
        ];
        assert_eq!(
            expand_snippets("it's my email address", snippets),
            "it's andy@example.com"
        );
        assert_eq!(expand_snippets("(my, email)", [("my email", "x")]), "(x)");
        assert_eq!(
            expand_snippets("check my emails", [("my email", "x")]),
            "check my emails"
        );
        assert_eq!(
            expand_snippets("sign off", [("sign off", "Thanks,\nAndy")]),
            "Thanks,\nAndy"
        );
    }

    #[test]
    fn expand_snippets_ignores_triggers_without_letters_or_digits() {
        let snippets = [("", "x"), ("--", "y")];
        assert_eq!(expand_snippets("a -- b", snippets), "a -- b");
    }

    #[test]
    fn strip_trailing_keyword_matches_the_final_word() {
        assert_eq!(
            strip_trailing_keyword("hello there submit", "submit").as_deref(),
            Some("hello there")
        );
        assert_eq!(
            strip_trailing_keyword("Hello there, Submit.", "submit").as_deref(),
            Some("Hello there")
        );
        assert_eq!(
            strip_trailing_keyword("Ship it  submit!  ", "Submit").as_deref(),
            Some("Ship it")
        );
        assert_eq!(
            strip_trailing_keyword("Submit.", "submit").as_deref(),
            Some("")
        );
    }

    #[test]
    fn strip_trailing_keyword_supports_phrases() {
        assert_eq!(
            strip_trailing_keyword("Sounds good. Send it.", "send it").as_deref(),
            Some("Sounds good.")
        );
        assert_eq!(strip_trailing_keyword("Sounds good, it.", "send it"), None);
    }

    #[test]
    fn strip_trailing_keyword_ignores_other_positions_and_words() {
        assert_eq!(
            strip_trailing_keyword("please submit the form by Friday", "submit"),
            None
        );
        assert_eq!(strip_trailing_keyword("I will resubmit", "submit"), None);
        assert_eq!(strip_trailing_keyword("It was submitted", "submit"), None);
        assert_eq!(strip_trailing_keyword("", "submit"), None);
        assert_eq!(strip_trailing_keyword("hello submit", ""), None);
        assert_eq!(strip_trailing_keyword("hello submit", "..."), None);
    }

    fn scratch(text: &str) -> Option<String> {
        scratch_before_keyword(text, "scratch that")
    }

    #[test]
    fn scratch_at_the_end_or_alone_leaves_what_came_first() {
        assert_eq!(scratch("One. Two. Scratch that.").as_deref(), Some("One."));
        assert_eq!(scratch("Draft email. Scratch that.").as_deref(), Some(""));
        assert_eq!(scratch("scratch that").as_deref(), Some(""));
        assert_eq!(
            scratch("One. Two. Scratch that. Scratch that. Three.").as_deref(),
            Some("Three.")
        );
    }

    #[test]
    fn scratch_handles_punctuation_variants() {
        for text in [
            "Keep. Drop this. Scratch that. new text",
            "Keep. Drop this, SCRATCH THAT! New text",
            "Keep. Drop this - scratch that - new text",
            "Keep. Drop this \u{2014} scratch that \u{2014} new text",
            "Keep. Drop this \"scratch that\" new text",
        ] {
            assert_eq!(scratch(text).as_deref(), Some("Keep. New text"), "{text}");
        }
    }

    #[test]
    fn scratch_treats_a_closing_quote_as_part_of_the_sentence_end() {
        assert_eq!(
            scratch("He said \"no.\" Drop this. Scratch that.").as_deref(),
            Some("He said \"no.\"")
        );
    }

    #[test]
    fn scratch_removes_a_finished_sentence_behind_a_lone_separator() {
        for text in [
            "Keep. Drop this. - Scratch that - next text.",
            "Keep. Drop this. \u{2014} scratch that \u{2014} next text.",
        ] {
            assert_eq!(scratch(text).as_deref(), Some("Keep. Next text."), "{text}");
        }
    }

    #[test]
    fn scratch_reads_past_abbreviations_that_never_end_a_sentence() {
        assert_eq!(
            scratch("Keep this. Send it to Dr. Smith. Scratch that. Next.").as_deref(),
            Some("Keep this. Next.")
        );
        assert_eq!(
            scratch("Keep this. Bring fruit, e.g. apples. Scratch that. Next.").as_deref(),
            Some("Keep this. Next.")
        );
    }

    #[test]
    fn scratch_ignores_the_keyword_inside_a_sentence() {
        assert_eq!(scratch("Please scratch that itch tonight."), None);
        assert_eq!(scratch("I'd scratch that, thanks."), None);
        assert_eq!(scratch("One. Scratch that itch."), None);
        assert_eq!(scratch("Nothing to see here."), None);
        assert_eq!(scratch(""), None);
    }

    #[test]
    fn scratch_supports_custom_keywords() {
        assert_eq!(
            scratch_before_keyword("One. Two. Undo. Three.", "Undo").as_deref(),
            Some("One. Three.")
        );
        assert_eq!(scratch_before_keyword("One. Two.", ""), None);
        assert_eq!(scratch_before_keyword("One. -- Two.", "--"), None);
    }

    #[test]
    fn scrub_before_keyword_uses_the_last_occurrence() {
        assert_eq!(
            scrub_before_keyword("One. Scrub that. Two. Scrub that. Three.", "scrub that")
                .as_deref(),
            Some("Three.")
        );
    }

    #[test]
    fn scrub_before_keyword_leaves_other_text_alone() {
        assert_eq!(
            scrub_before_keyword("Scrub the pan, then that.", "scrub that"),
            None
        );
        assert_eq!(scrub_before_keyword("", "scrub that"), None);
        assert_eq!(scrub_before_keyword("Hi Bob, scrub that, hey", ""), None);
        assert_eq!(scrub_before_keyword("Hi Bob, scrub that, hey", "   "), None);
        assert_eq!(scrub_before_keyword("Hi Bob, -- hey", "--"), None);
    }

    fn filter_transcription_output(
        text: &str,
        language: &str,
        custom_filler_words: &Option<Vec<String>>,
    ) -> String {
        let language = OutputLanguageEvidence::UserSelected(language.to_string());
        let filtered = remove_filler_words(text, &language, custom_filler_words, true);
        normalize_transcription_output(&filtered)
    }

    #[test]
    fn test_preserve_case_pattern() {
        assert_eq!(preserve_case_pattern("HELLO", "world"), "WORLD");
        assert_eq!(preserve_case_pattern("Hello", "world"), "World");
        assert_eq!(preserve_case_pattern("hello", "WORLD"), "WORLD");
    }

    #[test]
    fn test_extract_punctuation_uses_unicode_boundaries() {
        assert_eq!(extract_punctuation("你好。"), ("", "。"));
        assert_eq!(extract_punctuation("「你好」"), ("「", "」"));
        assert_eq!(extract_punctuation("你好！"), ("", "！"));
        assert_eq!(extract_punctuation("(hello"), ("(", ""));
        assert_eq!(extract_punctuation("GPT4,"), ("", ","));
    }

    #[test]
    fn test_filter_filler_words_with_punctuation() {
        let text = "Well, uhm, I think, uh. that's right";
        let result = filter_transcription_output(text, "en", &None);
        assert_eq!(result, "Well, I think, that's right");
        assert_eq!(
            filter_transcription_output("Uhm, so it works", "en", &None),
            "so it works"
        );
    }

    #[test]
    fn test_filter_stutter_longer_words() {
        let text = "Check data doc doc doc doc documentation.";
        let result = filter_transcription_output(text, "en", &None);
        assert_eq!(result, "Check data doc documentation.");
    }

    #[test]
    fn test_filter_stutter_mixed_case() {
        let text = "No NO no NO no";
        let result = filter_transcription_output(text, "en", &None);
        assert_eq!(result, "No");
    }

    #[test]
    fn test_filter_stutter_preserves_two_repetitions() {
        let text = "no no is fine";
        let result = filter_transcription_output(text, "en", &None);
        assert_eq!(result, "no no is fine");
    }

    #[test]
    fn test_filter_portuguese_preserves_um() {
        let text = "um gato bonito";
        let result = filter_transcription_output(text, "pt", &None);
        assert_eq!(result, "um gato bonito");
    }

    #[test]
    fn test_filter_unknown_evidence_removes_universal_keeps_gated() {
        let filtered = remove_filler_words(
            "uhh bueno hmm creo que um ha llegado",
            &OutputLanguageEvidence::Unknown,
            &None,
            true,
        );
        assert_eq!(
            normalize_transcription_output(&filtered),
            "bueno creo que um ha llegado"
        );

        let cyrillic = remove_filler_words(
            "хм я думаю ммм это работает",
            &OutputLanguageEvidence::Unknown,
            &None,
            true,
        );
        assert_eq!(
            normalize_transcription_output(&cyrillic),
            "я думаю это работает"
        );
    }

    #[test]
    fn test_filter_german_gated_fillers_require_evidence() {
        let text = "äh ich glaube ähm das passt";

        let unknown = remove_filler_words(text, &OutputLanguageEvidence::Unknown, &None, true);
        assert_eq!(normalize_transcription_output(&unknown), text);

        let result = filter_transcription_output(text, "de", &None);
        assert_eq!(result, "ich glaube das passt");
    }

    #[test]
    fn test_filter_detected_evidence_unlocks_gated_fillers() {
        let model = remove_filler_words(
            "um I think this works",
            &OutputLanguageEvidence::ModelDetected("en".to_string()),
            &None,
            true,
        );
        assert_eq!(normalize_transcription_output(&model), "I think this works");

        let text = remove_filler_words(
            "euh je pense que ça marche",
            &OutputLanguageEvidence::TextDetected("fr".to_string()),
            &None,
            true,
        );
        assert_eq!(
            normalize_transcription_output(&text),
            "je pense que ça marche"
        );
    }

    #[test]
    fn test_filter_master_toggle_disables_custom_and_builtin_removal() {
        let text = "um customword I think";
        let language = OutputLanguageEvidence::UserSelected("en".to_string());
        let custom = Some(vec!["customword".to_string()]);

        let result = remove_filler_words(text, &language, &custom, false);

        assert_eq!(result, text);
    }

    #[test]
    fn test_filter_custom_words_apply_without_language_evidence() {
        let custom = Some(vec!["customword".to_string()]);
        let text = "customword should be removed but um should remain";

        let filtered = remove_filler_words(text, &OutputLanguageEvidence::Unknown, &custom, true);
        let result = normalize_transcription_output(&filtered);

        assert_eq!(result, "should be removed but um should remain");
        assert_eq!(
            remove_filler_words(
                "So uhm ok",
                &OutputLanguageEvidence::Unknown,
                &Some(vec![]),
                true
            ),
            "So uhm ok"
        );
    }

    #[test]
    fn timed_words_merge_into_one_dictionary_entry_spanning_their_times() {
        let word = |t0, t1, text: &str| TimedText {
            t0,
            t1,
            text: text.to_string(),
        };
        let heard = vec![
            word(0, 200, "ask"),
            word(250, 400, "Charge"),
            word(400, 600, "B"),
            word(700, 900, "a"),
        ];
        let custom_words = vec!["ChargeBee".to_string()];
        assert_eq!(
            apply_custom_words_to_timed(&heard, &custom_words, 0.5),
            vec![
                word(0, 200, "ask"),
                word(250, 600, "ChargeBee"),
                word(700, 900, "a"),
            ]
        );
        assert_eq!(apply_custom_words_to_timed(&heard, &[], 0.5), heard);
    }

    fn assert_corrections(cases: &[(&str, &str, &str)]) {
        let threshold = crate::settings::get_default_settings().word_correction_threshold;
        let wrong: Vec<_> = cases
            .iter()
            .map(|(word, heard, written)| {
                let result = apply_custom_words(heard, &[word.to_string()], threshold);
                (word, heard, written, result)
            })
            .filter(|(_, _, written, result)| result != **written)
            .collect();
        assert!(wrong.is_empty(), "(word, heard, want, got): {wrong:#?}");
    }

    #[test]
    fn joining_a_split_name_keeps_the_words_around_it() {
        assert_corrections(&[
            ("Claude", "I gave cloud a task", "I gave Claude a task"),
            ("Claude", "ask a Claude agent", "ask a Claude agent"),
            ("ChargeBee", "Charge B is great", "ChargeBee is great"),
            ("ChargeBee", "Charge B he said", "ChargeBee he said"),
            ("ChargeBee", "a charge bee a day", "a ChargeBee a day"),
            ("ChargeBee", "I charge a B rate", "I charge a B rate"),
            ("IntraFi", "intra fi for us", "IntraFi for us"),
            ("IntraFi", "intra for us", "IntraFi for us"),
            ("IntraFi", "the intra fee team", "the IntraFi team"),
            ("IntraFi", "the intra phi team", "the IntraFi team"),
            ("Karat", "send Kara to me", "send Kara to me"),
            ("OpenAI", "open a ticket", "OpenAI a ticket"),
            ("OpenAI", "ask Open A I to", "ask OpenAI to"),
            ("ChatGPT", "Chat GP T for this", "ChatGPT for this"),
            ("Cloudflare", "the cloud for us", "the cloud for us"),
            ("Cloudflare", "the cloud flair site", "the Cloudflare site"),
            ("Vercel", "ver sell is up", "Vercel is up"),
            ("Codex", "code ex is up", "Codex is up"),
            ("Anthropic", "ant tropic is up", "Anthropic is up"),
            ("iPhone 16", "my iPhone 15", "my iPhone 15"),
            ("iPhone 16", "my i phone 16 too", "my iPhone 16 too"),
            (
                "ChargeBee",
                "you charge by default",
                "you charge by default",
            ),
            ("GitHub", "I get up early", "I get up early"),
            ("CloudKit", "the cloud it runs on", "the cloud it runs on"),
            ("Linear", "draw a line a bit", "draw a line a bit"),
            ("Linear", "line her up", "line her up"),
            ("Datadog", "what data do we have", "what data do we have"),
            ("Microsoft", "it is micro so we", "it is micro so we"),
            ("Cloudflare", "was a loud flare", "was a Cloudflare"),
            ("Andy Nguyen", "andy newen is", "Andy Nguyen is"),
            ("Salesforce", "sales fours is", "Salesforce is"),
            ("Perplexity", "perplex city is", "Perplexity is"),
        ]);
    }

    #[test]
    fn possessives_and_plurals_survive_a_correction() {
        assert_corrections(&[
            ("Karat", "Karat's cards", "Karat's cards"),
            ("Karat", "Karat’s cards", "Karat’s cards"),
            ("Karat", "it is \"karat's,\" not", "it is \"Karat's,\" not"),
            ("Karat", "KARAT'S CARDS", "KARAT'S CARDS"),
            ("Karat", "two Karats", "two Karats"),
            ("Karat", "the Karats' cards", "the Karats' cards"),
            ("iPhone", "two iphones.", "two iPhones."),
            ("Claude", "cloud's answer", "Claude's answer"),
            ("Claude", "the clouds", "the clouds"),
            ("ChargeBee", "the charge bee's API", "the ChargeBee's API"),
            ("ChargeBee", "Charge B's API", "ChargeBee's API"),
            ("ChargeBee", "both charge bees", "both ChargeBees"),
            ("Reuters", "a reuter's story", "a Reuters story"),
            ("Reuters", "Reuters' story", "Reuters' story"),
            ("McDonald's", "at mcdonalds", "at McDonald's"),
            ("McDonald's", "at McDonald’s", "at McDonald's"),
            ("Claude's", "cloud's answer", "Claude's answer"),
            ("Linux", "on linus", "on Linux"),
            ("Codex", "ask codecs", "ask Codex"),
            ("Supabase", "in supa bass", "in Supabase"),
            ("ClickHouse", "in click hows", "in ClickHouse"),
            ("IT", "it's working", "it's working"),
            ("Watt", "what's up", "what's up"),
            ("Leet", "let's go", "let's go"),
        ]);
        let both = ["HTTP".to_string(), "HTTPS".to_string()];
        assert_eq!(apply_custom_words("use https", &both, 0.18), "use HTTPS");
    }

    #[test]
    fn test_apply_custom_words_matches_ampersand_word() {
        let custom_words = vec!["R&D".to_string()];
        for text in [
            "send it to RD for review",
            "send it to R and D for review",
            "send it to R&D for review",
        ] {
            let result = apply_custom_words(text, &custom_words, 0.18);
            assert_eq!(result, "send it to R&D for review", "{text}");
        }
        assert_eq!(
            apply_custom_words("「Bespok。」", &["Bespoke".to_string()], 0.5),
            "「Bespoke。」"
        );
    }

    #[test]
    fn test_apply_custom_words_skips_cjk_fuzzy_matching() {
        let text = "你好。";
        let custom_words = vec!["你号".to_string()];
        let result = apply_custom_words(text, &custom_words, 1.0);
        assert_eq!(result, text);
    }
}
