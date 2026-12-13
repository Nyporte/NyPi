//! The one hybrid relevance both stores rank by (decisions D31, D77, D126): words and meaning
//! blended the same way for a memory (`episodic.rs`) and for a chunk of a note (`index.rs`).
//!
//! Words: lowercase alphanumeric runs (stopwords dropped, English words stemmed conservatively)
//! and every CJK character plus each pair of neighbors, scored by BM25 over the documents ranked
//! together and squashed as `s / (s + kappa)`. Meaning: the cosine of the query's vector and the
//! document's, when both were made by the same source, rescaled from the similarity of unrelated
//! text (0) to that of clearly related text (1). With both, keyword evidence adds to the meaning
//! as `s + (1 - s)·share·k`, so exact names and numbers help and never pull a meaning down.

use std::collections::HashMap;

/// BM25 parameters (the usual defaults).
const K1: f64 = 1.2;
const B: f64 = 0.75;
/// Background documents assumed in IDF, so a small store scores matches like a large one would.
const IDF_PRIOR_DOCS: f64 = 20.0;

/// Chinese particles and pronouns that, alone, match almost any sentence ("的" joined a question
/// about a dentist to a memory about a cat). Pairs containing them are still indexed.
const CJK_STOP_CHARS: [char; 20] = [
    '的', '了', '是', '我', '你', '他', '她', '在', '吗', '呢', '吧', '啊', '和', '有', '也', '都', '就', '这', '那',
    '个',
];

const STOPWORDS: [&str; 32] = [
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "is", "are", "was", "were", "be", "it",
    "that", "this", "at", "by", "as", "from", "i", "my", "me", "you", "your", "we", "our", "do", "does",
];

/// How words and meaning make one relevance from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blend {
    /// Keyword relevance is `s / (s + kappa)` for BM25 score `s`; kappa is about one solid match.
    pub kappa: f64,
    /// Cosine similarity of unrelated text for the embedding source; it maps to relevance 0.
    pub baseline: f64,
    /// Cosine similarity of clearly related text; it maps to relevance 1.
    pub full: f64,
    /// How much keyword relevance adds to semantic relevance.
    pub keywords: f64,
}

impl Default for Blend {
    /// Calibrated on centered vectors: relevant memories score 0.27 to 0.6, the best unrelated
    /// one at most 0.23 (decision D33).
    fn default() -> Self {
        Blend { kappa: 2.0, baseline: 0.17, full: 0.65, keywords: 0.5 }
    }
}

impl Blend {
    /// Keyword relevance from a BM25 score.
    pub fn lexical(&self, bm25: f64) -> f64 {
        bm25 / (bm25 + self.kappa.max(0.01))
    }

    /// Semantic relevance from a cosine similarity.
    pub fn semantic(&self, cosine: f64) -> f64 {
        let baseline = self.baseline.clamp(-1.0, 0.99);
        let full = self.full.clamp(baseline + 0.01, 1.0);
        ((cosine - baseline) / (full - baseline)).clamp(0.0, 1.0)
    }

    /// One relevance from the two: keywords alone without a comparable vector.
    pub fn relevance(&self, lexical: f64, semantic: Option<f64>) -> f64 {
        match semantic {
            Some(similarity) => similarity + (1.0 - similarity) * self.keywords.clamp(0.0, 1.0) * lexical,
            None => lexical,
        }
    }
}

/// The documents ranked together, tokenized once, with what BM25 needs of them.
pub struct Corpus {
    docs: Vec<Vec<String>>,
    frequency: HashMap<String, usize>,
    average: f64,
}

impl Corpus {
    /// The corpus of these documents' texts, in order.
    pub fn new<'a>(texts: impl IntoIterator<Item = &'a str>) -> Corpus {
        let docs: Vec<Vec<String>> = texts.into_iter().map(tokens).collect();
        let average = docs.iter().map(Vec::len).sum::<usize>() as f64 / (docs.len() as f64).max(1.0);
        let mut frequency: HashMap<String, usize> = HashMap::new();
        for doc in &docs {
            let mut seen: Vec<&String> = doc.iter().collect();
            seen.sort();
            seen.dedup();
            for term in seen {
                *frequency.entry(term.clone()).or_default() += 1;
            }
        }
        Corpus { docs, frequency, average }
    }

    /// A query's distinct terms, for `bm25`.
    pub fn terms(query: &str) -> Vec<String> {
        let mut terms = tokens(query);
        terms.sort();
        terms.dedup();
        terms
    }

    /// The BM25 score of document `index` for `terms`.
    pub fn bm25(&self, index: usize, terms: &[String]) -> f64 {
        let Some(doc) = self.docs.get(index) else { return 0.0 };
        let n = self.docs.len() as f64;
        let length = doc.len() as f64;
        terms
            .iter()
            .map(|term| {
                let tf = doc.iter().filter(|t| *t == term).count() as f64;
                if tf == 0.0 {
                    return 0.0;
                }
                let df = *self.frequency.get(term).unwrap_or(&0) as f64;
                let idf = (1.0 + (n + IDF_PRIOR_DOCS - df + 0.5) / (df + 0.5)).ln();
                idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * length / self.average.max(1.0)))
            })
            .sum()
    }
}

/// Words for the index: lowercase alphanumeric runs (stopwords dropped, English words stemmed),
/// and every CJK character plus each pair of neighbors, since CJK text has no spaces between words.
pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_word = |word: &mut String, out: &mut Vec<String>| {
        if !word.is_empty() && !STOPWORDS.contains(&word.as_str()) {
            out.push(stem(word));
        }
        word.clear();
    };
    let flush_cjk = |cjk: &mut Vec<char>, out: &mut Vec<String>| {
        for (i, c) in cjk.iter().enumerate() {
            if !CJK_STOP_CHARS.contains(c) {
                out.push(c.to_string());
            }
            if let Some(next) = cjk.get(i + 1) {
                out.push(format!("{c}{next}"));
            }
        }
        cjk.clear();
    };
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_cjk(c) {
            flush_word(&mut word, &mut out);
            cjk.push(c);
        } else if c.is_alphanumeric() {
            flush_cjk(&mut cjk, &mut out);
            word.push(c);
        } else {
            flush_word(&mut word, &mut out);
            flush_cjk(&mut cjk, &mut out);
        }
    }
    flush_word(&mut word, &mut out);
    flush_cjk(&mut cjk, &mut out);
    out
}

/// Fold English inflections (plurals, -ed, -ing) so "bikes" finds "bike" and "booked" finds
/// "book". Porter's step 1, without its later steps: those merge words of different meaning
/// ("editor" and "edit"), which hurts a small personal store more than a missed match. Both the
/// documents and the query go through it, so a stem only has to be consistent, not a real word.
pub fn stem(word: &str) -> String {
    if word.len() <= 3 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return word.to_string();
    }
    let w = word;
    // Plurals and third person.
    let w = if let Some(base) = w.strip_suffix("sses") {
        format!("{base}ss")
    } else if let Some(base) = w.strip_suffix("ies").filter(|b| b.len() >= 2) {
        format!("{base}y")
    } else if w.ends_with("ss") || w.ends_with("us") || w.ends_with("is") {
        w.to_string()
    } else if let Some(base) = ["ches", "shes", "xes", "zes"].iter().find_map(|s| w.strip_suffix(s).map(|b| (b, s))) {
        format!("{}{}", base.0, &base.1[..base.1.len() - 2])
    } else if let Some(base) = w.strip_suffix('s') {
        base.to_string()
    } else {
        w.to_string()
    };
    // Past tense and participles.
    if w.ends_with("eed") {
        return w;
    }
    if let Some(base) = w.strip_suffix("ied").filter(|b| b.len() >= 2) {
        return format!("{base}y");
    }
    let base = w.strip_suffix("ing").filter(|b| b.len() >= 3).or_else(|| w.strip_suffix("ed").filter(|b| b.len() >= 3));
    match base {
        Some(base) if base.bytes().any(is_vowel) => restore(base),
        _ => w,
    }
}

fn is_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

/// Undo what removing -ed or -ing leaves behind: a doubled consonant ("running"), or a missing
/// silent e ("making", "loved").
fn restore(base: &str) -> String {
    let b = base.as_bytes();
    let n = b.len();
    if ["at", "bl", "iz"].iter().any(|s| base.ends_with(s)) {
        return format!("{base}e");
    }
    if n >= 2 && b[n - 1] == b[n - 2] && !is_vowel(b[n - 1]) && !matches!(b[n - 1], b'l' | b's' | b'z') {
        return base[..n - 1].to_string();
    }
    // A short stem, consonant-vowel-consonant ("mak", "lov"), had an e; "w", "x", "y" never end one.
    let cvc = n >= 3
        && !is_vowel(b[n - 3])
        && is_vowel(b[n - 2])
        && !is_vowel(b[n - 1])
        && !matches!(b[n - 1], b'w' | b'x' | b'y');
    if cvc && b[..n - 2].iter().filter(|c| is_vowel(**c)).count() == 0 {
        return format!("{base}e");
    }
    base.to_string()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff)
}

pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b).map(|(x, y)| f64::from(*x) * f64::from(*y)).sum();
    let norm = |v: &[f32]| v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    let denominator = norm(a) * norm(b);
    if denominator == 0.0 { 0.0 } else { dot / denominator }
}

/// A query's vector made ready once for a whole ranking (PERF-2): its components widened to
/// `f64` and its norm worked out a single time, then compared against each stored vector as the
/// index keeps it (little-endian `f32` bytes) without decoding the vector into a `Vec` of its own.
///
/// The arithmetic is exactly `cosine`'s, in the same order (the dot product summed from the
/// first component, each norm the square root of the summed squares, the query's norm first in
/// the product), so a ranking by it is bit for bit the ranking by `cosine`; the query is not
/// divided by its norm up front, since that would round differently.
pub(crate) struct QueryVector {
    values: Vec<f64>,
    norm: f64,
}

impl QueryVector {
    pub(crate) fn new(query: &[f32]) -> QueryVector {
        let values: Vec<f64> = query.iter().map(|x| f64::from(*x)).collect();
        let norm = values.iter().map(|x| x.powi(2)).sum::<f64>().sqrt();
        QueryVector { values, norm }
    }

    /// `cosine(query, stored)` for `stored` given as its little-endian `f32` bytes: 0 when the
    /// lengths differ, either is empty, or either has no length.
    pub(crate) fn cosine_le(&self, bytes: &[u8]) -> f64 {
        if !bytes.len().is_multiple_of(4) || bytes.len() / 4 != self.values.len() || self.values.is_empty() {
            return 0.0;
        }
        // Read twice rather than collected: the bytes are borrowed from SQLite's row.
        let stored = || bytes.chunks_exact(4).map(|b| f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        let dot: f64 = self.values.iter().zip(stored()).map(|(x, y)| x * y).sum();
        let norm = stored().map(|y| y.powi(2)).sum::<f64>().sqrt();
        let denominator = self.norm * norm;
        if denominator == 0.0 { 0.0 } else { dot / denominator }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query made ready once ranks bit for bit as `cosine` does, from the bytes the index
    /// keeps, in every case `cosine` treats apart (a length that differs, nothing, no length).
    #[test]
    fn a_prepared_query_scores_exactly_as_cosine_does() {
        let bytes = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
        };
        for dims in [1, 3, 64, 257] {
            let query: Vec<f32> = (0..dims).map(|_| next()).collect();
            let prepared = QueryVector::new(&query);
            for _ in 0..20 {
                let stored: Vec<f32> = (0..dims).map(|_| next()).collect();
                let expected = cosine(&query, &stored);
                assert_eq!(prepared.cosine_le(&bytes(&stored)).to_bits(), expected.to_bits(), "{dims} dimensions");
            }
            assert_eq!(prepared.cosine_le(&bytes(&vec![0.0; dims])), cosine(&query, &vec![0.0; dims]));
            assert_eq!(prepared.cosine_le(&bytes(&vec![0.5; dims + 1])), 0.0, "another length");
            assert_eq!(prepared.cosine_le(&[1, 2, 3]), 0.0, "not whole numbers");
        }
        assert_eq!(QueryVector::new(&[]).cosine_le(&[]), cosine(&[], &[]));
        assert_eq!(QueryVector::new(&[0.0, 0.0]).cosine_le(&bytes(&[1.0, 2.0])), 0.0);
    }

    #[test]
    fn tokens_split_words_and_cjk() {
        assert_eq!(tokens("The user prefers Rust, not Go."), ["user", "prefer", "rust", "not", "go"]);
        assert_eq!(tokens("喜欢 Rust"), ["喜", "喜欢", "欢", "rust"]);
        assert_eq!(tokens("我的猫"), ["我的", "的猫", "猫"], "particles alone are not keywords");
    }

    #[test]
    fn stems_fold_inflections_consistently() {
        let pairs = [
            ("bikes", "bike"),
            ("grandmothers", "grandmother"),
            ("tyres", "tyre"),
            ("boxes", "box"),
            ("matches", "match"),
            ("stories", "story"),
            ("classes", "class"),
            ("booked", "book"),
            ("running", "run"),
            ("making", "make"),
            ("loved", "love"),
            ("biking", "bike"),
            ("studied", "study"),
            ("hopped", "hop"),
            ("hoped", "hope"),
            ("related", "relate"),
        ];
        for (word, base) in pairs {
            assert_eq!(stem(word), stem(base), "{word} and {base}");
        }
        for unchanged in ["bus", "virus", "analysis", "need", "thing", "sing", "editor", "rust", "café"] {
            assert_eq!(stem(unchanged), unchanged);
        }
        assert_ne!(stem("editor"), stem("edit"), "derivations that change meaning stay apart");
    }

    /// Words alone, meaning alone, and both: the blend's three cases on one scale.
    #[test]
    fn the_blend_puts_words_and_meaning_on_one_scale() {
        let corpus = Corpus::new(["the server atlas runs nginx", "a note about cats", "atlas atlas atlas"]);
        let terms = Corpus::terms("atlas");
        assert!(corpus.bm25(0, &terms) > 0.0 && corpus.bm25(1, &terms) == 0.0);
        assert!(corpus.bm25(2, &terms) > corpus.bm25(0, &terms), "more mentions score higher");
        let blend = Blend::default();
        assert_eq!(blend.semantic(0.17), 0.0);
        assert_eq!(blend.semantic(0.65), 1.0);
        let lexical = blend.lexical(corpus.bm25(0, &terms));
        assert_eq!(blend.relevance(lexical, None), lexical);
        let both = blend.relevance(lexical, Some(0.5));
        assert!(both > 0.5 && both < 1.0, "words add to a meaning, never take from it: {both}");
    }
}
