//! Searching transcripts.
//!
//! A straight scan of the `.transcript.json` files, not an index: transcripts
//! only cover the last week of wanted recordings, so there are at most a few
//! thousand short files. Matching is by substring on folded text rather than
//! by word tokens, because tokenizers built for Latin text (SQLite FTS5's
//! unicode61 included) treat Devanagari and Gujarati vowel signs as
//! diacritics to strip or split on, which breaks Hindi and Gujarati words.

use std::path::Path;

use serde::Serialize;

use crate::recordings::{self, Recording};
use crate::transcribe;

/// Most hits returned; `total` still counts them all.
pub const MAX_HITS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    /// The recording, relative to the recordings folder.
    pub path: String,
    pub freq: String,
    pub net: Option<String>,
    /// When the recording started.
    pub start_unix: f64,
    /// Where the over starts in the recording.
    pub offset_sec: f64,
    pub duration_sec: f64,
    pub text: String,
    /// The language the over was heard in, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Results {
    pub hits: Vec<Hit>,
    pub total: usize,
    /// How many recordings had a transcript to look in.
    pub searched: usize,
}

/// Lower case, punctuation as spaces, runs of spaces as one. Letters and the
/// vowel signs and viramas of Indic scripts are kept as they are.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = true;
    for c in s.chars().flat_map(char::to_lowercase) {
        let gap = c.is_whitespace() || c.is_ascii_punctuation() || matches!(c, '।' | '॥' | '…' | '“' | '”' | '‘' | '’' | '–' | '—' | '¿' | '¡');
        if gap {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// The query's words, folded. Empty when there's nothing to look for.
pub fn terms(query: &str) -> Vec<String> {
    fold(query).split(' ').filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Whether every term is somewhere in `text` (in any order, as part of a word
/// too, so "vu2" finds "VU22PR").
pub fn matches(text: &str, terms: &[String]) -> bool {
    let t = fold(text);
    !terms.is_empty() && terms.iter().all(|w| t.contains(w.as_str()))
}

/// Overs whose text has every term, newest first.
pub fn search(base: &Path, recs: &[Recording], query: &str) -> Results {
    let terms = terms(query);
    let mut hits = Vec::new();
    let mut searched = 0;
    for rec in recs {
        let Some(t) = transcribe::read(&base.join(&rec.path)) else { continue };
        searched += 1;
        if terms.is_empty() {
            continue;
        }
        for o in t.overs.iter().filter(|o| matches(&o.text, &terms)) {
            hits.push(Hit {
                path: rec.path.clone(),
                freq: rec.freq.clone(),
                net: rec.net.clone(),
                start_unix: rec.start_unix,
                offset_sec: o.offset_sec,
                duration_sec: o.duration_sec,
                text: o.text.clone(),
                language: o.language.clone(),
            });
        }
    }
    hits.sort_by(|a, b| (b.start_unix + b.offset_sec).total_cmp(&(a.start_unix + a.offset_sec)));
    let total = hits.len();
    hits.truncate(MAX_HITS);
    Results { hits, total, searched }
}

/// Scans the recordings folder and searches it.
pub fn search_folder(base: &Path, query: &str) -> Results {
    search(base, &recordings::scan(base), query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::{OverText, Transcript};

    #[test]
    fn folding_keeps_indic_words_whole() {
        assert_eq!(fold("  Good morning, VU22PR!  Signal 5/9. "), "good morning vu22pr signal 5 9");
        assert_eq!(fold("नमस्ते, आज का मौसम बहुत अच्छा है।"), "नमस्ते आज का मौसम बहुत अच्छा है");
        assert_eq!(fold("કેમ છો? આજે નેટ છે."), "કેમ છો આજે નેટ છે");
        assert_eq!(terms(" ,. "), Vec::<String>::new());
    }

    #[test]
    fn every_term_must_match_in_any_order() {
        let t = terms("vu2 MAUSAM");
        assert!(!matches("VU22PR here", &t));
        assert!(matches("this is VU22PR, aaj ka mausam", &t));
        assert!(matches("मौसम बहुत अच्छा", &terms("मौसम")));
        assert!(matches("आज का मौसम", &terms("आज मौसम")));
        assert!(!matches("आज का मासम", &terms("मौसम")), "a different vowel sign is a different word");
        assert!(matches("કેમ છો, આજે નેટ", &terms("નેટ")));
        assert!(!matches("anything", &[]));
    }

    #[test]
    fn searches_transcripts_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let rec = |path: &str, start: f64, net: Option<&str>| Recording {
            path: path.into(),
            freq: "145.400".into(),
            net: net.map(String::from),
            start_unix: start,
            duration_sec: Some(30.0),
            bytes: 1,
            overs: vec![],
        };
        let over = |offset: f64, text: &str| OverText { offset_sec: offset, duration_sec: 3.0, text: text.into(), language: Some("en".into()) };
        let recs = vec![rec("a.mp3", 1000.0, None), rec("Nets/Morning/b.mp3", 2000.0, Some("Morning")), rec("c.mp3", 3000.0, None)];
        std::fs::create_dir_all(base.join("Nets/Morning")).unwrap();
        let write = |p: &str, overs: Vec<OverText>| transcribe::write(&base.join(p), &Transcript { model: "m".into(), language: "auto".into(), overs, ..Default::default() }).unwrap();
        write("a.mp3", vec![over(0.0, "VU22PR checking in"), over(10.0, "nothing here")]);
        write("Nets/Morning/b.mp3", vec![over(2.0, "Thanks VU22PR, 5 by 9"), over(20.0, "vu22pr again")]);
        // c.mp3 has no transcript

        let r = search(base, &recs, "vu22pr");
        assert_eq!(r.searched, 2);
        assert_eq!(r.total, 3);
        let at: Vec<(&str, f64)> = r.hits.iter().map(|h| (h.path.as_str(), h.offset_sec)).collect();
        assert_eq!(at, [("Nets/Morning/b.mp3", 20.0), ("Nets/Morning/b.mp3", 2.0), ("a.mp3", 0.0)]);
        assert_eq!(r.hits[0].net.as_deref(), Some("Morning"));
        assert_eq!(r.hits[0].language.as_deref(), Some("en"));
        assert_eq!(search(base, &recs, "5 by 9").total, 1);
        assert_eq!(search(base, &recs, "  ").total, 0);
        assert_eq!(search(base, &recs, "  ").searched, 2);
    }
}
