//! Checks the dictionary matcher against the plain one it replaced, which measured the edit
//! distance and compared the Soundex codes of every pair of similar length.

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

use super::*;

/// The matcher as version 1.2.0 shipped it.
mod reference {
    use natural::phonetics::soundex;
    use strsim::levenshtein;

    use super::super::{WordSpan, build_match_key, extract_punctuation, preserve_case_pattern};

    struct Key {
        word_index: usize,
        key: String,
    }

    fn keys(word: &str, word_index: usize) -> Vec<Key> {
        let primary_key = build_match_key(word);
        let mut keys = Vec::new();
        if is_supported(&primary_key) {
            keys.push(Key {
                word_index,
                key: primary_key.clone(),
            });
        }
        if word.contains('&') {
            let expanded_key = build_match_key(&word.replace('&', " and "));
            if is_supported(&expanded_key) && expanded_key != primary_key {
                keys.push(Key {
                    word_index,
                    key: expanded_key,
                });
            }
        }
        keys
    }

    fn is_supported(key: &str) -> bool {
        !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric())
    }

    fn supports_soundex(key: &str) -> bool {
        !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic())
    }

    fn sounds_same(a: &str, b: &str) -> bool {
        supports_soundex(a) && supports_soundex(b) && soundex(a, b)
    }

    fn best<'a>(
        candidate: &str,
        custom_words: &'a [String],
        keys: &[Key],
        threshold: f64,
    ) -> Option<(&'a String, f64)> {
        if !is_supported(candidate) || candidate.chars().count() > 50 {
            return None;
        }
        let mut best_match = None;
        let mut best_score = f64::MAX;
        for key in keys {
            let candidate_len = candidate.chars().count();
            let custom_word_len = key.key.chars().count();
            let len_diff = candidate_len.abs_diff(custom_word_len) as f64;
            let max_len = candidate_len.max(custom_word_len) as f64;
            let max_allowed_diff = (max_len * 0.25).max(2.0);
            if len_diff > max_allowed_diff {
                continue;
            }
            let levenshtein_score = levenshtein(candidate, &key.key) as f64 / max_len;
            let combined_score = if sounds_same(candidate, &key.key) {
                levenshtein_score * 0.3
            } else {
                levenshtein_score
            };
            if combined_score < threshold && combined_score < best_score {
                best_match = Some(&custom_words[key.word_index]);
                best_score = combined_score;
            }
        }
        best_match.map(|m| (m, best_score))
    }

    pub fn spans(words: &[&str], custom_words: &[String], threshold: f64) -> Vec<WordSpan> {
        let keys: Vec<Key> = custom_words
            .iter()
            .enumerate()
            .flat_map(|(index, word)| self::keys(word, index))
            .collect();
        let mut result = Vec::new();
        let mut i = 0;
        while i < words.len() {
            let mut best_match: Option<(usize, &String, f64)> = None;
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
                let ngram: String = ngram_words.iter().map(|w| build_match_key(w)).collect();
                if let Some((replacement, score)) = best(&ngram, custom_words, &keys, threshold)
                    && best_match.as_ref().is_none_or(|(_, _, best)| score < *best)
                {
                    best_match = Some((n, replacement, score));
                }
            }
            let (len, text) = match best_match {
                Some((n, replacement, _)) => {
                    let (prefix, _) = extract_punctuation(words[i]);
                    let (_, suffix) = extract_punctuation(words[i + n - 1]);
                    let corrected = preserve_case_pattern(words[i], replacement);
                    (n, format!("{prefix}{corrected}{suffix}"))
                }
                None => (1, words[i].to_string()),
            };
            result.push(WordSpan {
                start: i,
                len,
                text,
            });
            i += len;
        }
        result
    }
}

struct Rng(u64);

impl Rng {
    /// SplitMix64, so a failing seed fails on every Mac.
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

const THRESHOLDS: [f64; 9] = [0.0, 0.05, 0.1, 0.18, 0.2, 0.3, 0.5, 1.0, 1.5];

/// Characters with a rule of their own in the matcher: Soundex's groups, vowels, h and w,
/// digits, `&`, accents, CJK, emoji, and letters whose lowercase is ASCII (the Kelvin sign) or
/// two characters (`İ`).
const ODD: &str = "&&149éßİ\u{212a}東京ひ🎉\u{200d}\u{301}'-.HWZIⅧ²";

/// A word from few letters, so that many pairs are one or two edits apart.
fn random_word(rng: &mut Rng, max_len: usize) -> String {
    let letters = rng.pick(&[
        "ab",
        "aeiouhw",
        "bfpvcgkdtlmnr",
        "abcdefghijklmnopqrstuvwxyz",
    ]);
    let odd: Vec<char> = ODD.chars().collect();
    let has_odd = rng.below(4) == 0;
    let upper = rng.below(4);
    let mut word = String::new();
    for index in 0..1 + rng.below(max_len) {
        if has_odd && rng.below(5) == 0 {
            word.push(rng.pick(&odd));
            continue;
        }
        let letter = char::from(rng.pick(letters.as_bytes()));
        if upper == 0 || (upper == 1 && index == 0) {
            word.push(letter.to_ascii_uppercase());
        } else {
            word.push(letter);
        }
    }
    word
}

/// `word` with up to three characters changed, added, dropped or swapped, as a mishearing.
fn misheard(rng: &mut Rng, word: &str) -> String {
    let mut chars: Vec<char> = word.chars().collect();
    for _ in 0..rng.below(4) {
        if chars.is_empty() {
            break;
        }
        let at = rng.below(chars.len());
        let letter = char::from(rng.pick(b"abcdehklmnorstw19"));
        match rng.below(5) {
            0 => chars[at] = letter,
            1 => chars.insert(at, letter),
            2 => drop(chars.remove(at)),
            3 => chars.insert(at, ' '),
            _ => {
                let other = rng.below(chars.len());
                chars.swap(at, other);
            }
        }
    }
    chars.into_iter().collect()
}

fn random_len(rng: &mut Rng) -> usize {
    match rng.below(20) {
        0 => 80,
        1..=3 => 25,
        _ => 9,
    }
}

fn random_dictionary(rng: &mut Rng) -> Vec<String> {
    let size = rng.pick(&[0, 1, 2, 10, 40]);
    let mut words: Vec<String> = Vec::new();
    for _ in 0..size {
        let len = random_len(rng);
        let word = match rng.below(8) {
            // Near and exact copies tie, so the order of the dictionary decides.
            0 | 1 if !words.is_empty() => {
                let index = rng.below(words.len());
                misheard(rng, &words[index].clone())
            }
            2 if !words.is_empty() => words[rng.below(words.len())].to_uppercase(),
            3 => format!("{} {}", random_word(rng, len), random_word(rng, 6)),
            4 => format!("{}&{}", random_word(rng, 3), random_word(rng, 3)),
            _ => random_word(rng, len),
        };
        words.push(word);
    }
    words
}

fn random_text(rng: &mut Rng, dictionary: &[String]) -> String {
    let mut text = String::new();
    for _ in 0..1 + rng.below(25) {
        let len = random_len(rng);
        let word = if !dictionary.is_empty() && rng.below(2) == 0 {
            let entry = dictionary[rng.below(dictionary.len())].replace('&', " and ");
            misheard(rng, &entry)
        } else {
            random_word(rng, len)
        };
        let before = rng.pick(&["", "", "", "", "(", "“", "¿"]);
        let after = rng.pick(&["", "", "", "", "", ",", ".", "?!", "。"]);
        write!(text, "{before}{word}{after} ").unwrap();
    }
    text
}

fn parts(spans: Vec<WordSpan>) -> Vec<(usize, usize, String)> {
    spans
        .into_iter()
        .map(|span| (span.start, span.len, span.text))
        .collect()
}

/// Compares both matchers over `cases` random texts and returns how many words they corrected.
fn compare(seed: u64, cases: usize) -> usize {
    let mut rng = Rng(seed);
    let mut fixed = 0;
    for case in 0..cases {
        let dictionary = random_dictionary(&mut rng);
        let text = random_text(&mut rng, &dictionary);
        let words: Vec<&str> = text.split_whitespace().collect();
        for threshold in THRESHOLDS {
            let new = parts(custom_word_spans(&words, &dictionary, threshold));
            let old = parts(reference::spans(&words, &dictionary, threshold));
            assert_eq!(
                new, old,
                "seed {seed} case {case} threshold {threshold} {dictionary:?}"
            );
            fixed += new
                .iter()
                .filter(|(start, len, text)| *len > 1 || text != words[*start])
                .count();
        }
    }
    fixed
}

/// `compare` on four threads, because the reference is slow in a debug build.
fn compare_on_threads(first_seed: u64, cases_each: usize) -> usize {
    std::thread::scope(|scope| {
        let runs: Vec<_> = (first_seed..first_seed + 4)
            .map(|seed| scope.spawn(move || compare(seed, cases_each)))
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).sum()
    })
}

#[test]
fn matcher_agrees_with_the_reference_on_random_text() {
    let fixed = compare_on_threads(1, 750);
    assert!(fixed > 50_000, "only {fixed} corrections compared");
}

/// The same over 200,000 texts, for a change to the matcher. Takes about 30 seconds in release.
#[test]
#[ignore = "slow in a debug build"]
fn matcher_agrees_with_the_reference_on_much_random_text() {
    let fixed = compare_on_threads(10, 50_000);
    println!("{fixed} corrections agree");
}

#[test]
fn fewest_edits_never_exceeds_the_edit_distance() {
    let mut rng = Rng(4);
    for _ in 0..50_000 {
        let len = random_len(&mut rng);
        let word = build_match_key(&random_word(&mut rng, len));
        let other = build_match_key(&misheard(&mut rng, &word));
        if !is_supported_fuzzy_key(&word) || !is_supported_fuzzy_key(&other) {
            continue;
        }
        let fewest = fewest_edits(
            word.len().abs_diff(other.len()),
            letter_set(&word),
            letter_set(&other),
        );
        assert!(fewest <= levenshtein(&word, &other), "{word} {other}");
    }
}

#[test]
fn the_first_of_two_equal_matches_wins() {
    let apply = |dictionary: [&str; 2]| {
        apply_custom_words("ask karot now", &dictionary.map(String::from), 0.18)
    };
    assert_eq!(apply(["Karat", "Karet"]), "ask Karat now");
    assert_eq!(apply(["Karet", "Karat"]), "ask Karet now");
}

#[test]
fn a_score_equal_to_the_threshold_does_not_match() {
    // One wrong letter of ten, and a different sound: a score of exactly 0.1.
    let dictionary = ["abcdefghij".to_string()];
    assert_eq!(
        apply_custom_words("xbcdefghij", &dictionary, 0.1),
        "xbcdefghij"
    );
    assert_eq!(
        apply_custom_words("xbcdefghij", &dictionary, 0.1001),
        "abcdefghij"
    );
}

#[test]
fn words_longer_than_64_letters_match() {
    let heard = "ab".repeat(25);
    let entry = format!("{heard}{}", "c".repeat(16));
    assert_eq!(entry.len(), 66);
    let dictionary = [entry.clone()];
    assert_eq!(apply_custom_words(&heard, &dictionary, 0.18), entry);
    // A heard word over 50 letters never matches, even spelled right.
    let shouted = entry.to_uppercase();
    assert_eq!(apply_custom_words(&shouted, &dictionary, 0.18), shouted);
}

const EVERYDAY: &str = "the of and to in is you that it he was for on are as with his they I at be \
    this have from or one had by word but not what all were we when your can said there use an \
    each which she do how their if will up other about out many then them these so some her would \
    make like him into time has look two more write go see number no way could people my than \
    first water been call who its now find long down day did get come made may part over new \
    sound take only little work know place year live me back give most very after thing our just \
    name good sentence think say great where help through much before line right too mean old any \
    same tell follow came want show also around form three small set put end does another well \
    large must big even such because turn here why ask went read need land different home us move \
    try kind hand picture again change off play spell away animal house point page letter answer \
    found study still learn should world review deploy meeting customer tomorrow message account \
    update issue branch button screen window setting transcript";

/// Entries as people add them: names and terms, one in five with two words.
fn bench_dictionary(size: usize) -> Vec<String> {
    let list = std::fs::read_to_string("/usr/share/dict/words").unwrap();
    let list: Vec<&str> = list
        .lines()
        .filter(|word| (4..=12).contains(&word.len()))
        .collect();
    let mut rng = Rng(7);
    (0..size)
        .map(|_| {
            let first = capitalize_first(rng.pick(&list));
            match rng.below(5) {
                0 => format!("{first} {}", rng.pick(&list)),
                _ => first,
            }
        })
        .collect()
}

/// Everyday speech, where one word in 33 is a dictionary entry and half of those are misheard.
fn bench_text(size: usize, dictionary: &[String]) -> String {
    let everyday: Vec<&str> = EVERYDAY.split_whitespace().collect();
    let mut rng = Rng(11);
    let mut words: Vec<String> = Vec::new();
    while words.len() < size {
        let mut word = rng.pick(&everyday).to_string();
        if !dictionary.is_empty() && rng.below(33) == 0 {
            word = dictionary[rng.below(dictionary.len())].to_lowercase();
            if rng.below(2) == 0 {
                word = misheard(&mut rng, &word);
            }
        }
        word.push_str(match rng.below(40) {
            0..=2 => ".",
            3..=5 => ",",
            _ => "",
        });
        words.extend(word.split_whitespace().map(str::to_string));
    }
    words.truncate(size);
    words.join(" ")
}

/// Times one matcher. `BENCH="old 100 500 20"` runs the reference 20 times over a dictionary of
/// 100 and a text of 500 words, and `new` runs the matcher the app uses.
#[test]
#[ignore = "benchmark"]
fn bench_matcher() {
    let spec = std::env::var("BENCH").unwrap_or("new 100 500 20".into());
    let parts: Vec<&str> = spec.split_whitespace().collect();
    let number = |index: usize| parts[index].parse::<usize>().unwrap();
    let dictionary = bench_dictionary(number(1));
    let text = bench_text(number(2), &dictionary);
    let words: Vec<&str> = text.split_whitespace().collect();
    let matcher = match parts[0] {
        "old" => reference::spans,
        _ => custom_word_spans,
    };
    let mut runs: Vec<f64> = (0..number(3))
        .map(|_| {
            let begun = Instant::now();
            black_box(matcher(&words, &dictionary, 0.18));
            begun.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    // No runs measures the setup alone, to subtract its instructions.
    if let Some(min) = runs.first() {
        let median = runs[runs.len() / 2];
        println!("{spec}: median {median:.1} us, min {min:.1} us");
    }
}
