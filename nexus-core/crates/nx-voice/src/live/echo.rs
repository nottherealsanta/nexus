//! Echo guard for Cascade voice: a short history of assistant audio actually sent to the client and a pure
//! matcher that recognizes a user turn whose words were picked up from that playback.

use std::cmp::Ordering;

pub const ECHO_TAIL_S: f64 = 1.5;
pub const ECHO_MIN_DROP_WORDS: usize = 3;
pub const ECHO_MIN_PREFIX_WORDS: usize = 4;
pub const ECHO_WORD_SIMILARITY: f64 = 0.85;
pub const CLIENT_BUFFER_S: f64 = 0.25;
const ECHO_HISTORY_KEEP_S: f64 = 10.0;
const ECHO_HISTORY_MAX: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackEntry {
    pub text: String,
    pub is_clause: bool,
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, Default)]
pub struct EchoHistory {
    entries: Vec<PlaybackEntry>,
}

impl EchoHistory {
    pub fn record(&mut self, text: impl Into<String>, is_clause: bool, start: f64, end: f64, now: f64) {
        let text = text.into();
        if text.trim().is_empty() || !start.is_finite() || !end.is_finite() {
            return;
        }
        self.prune(now);
        self.entries.push(PlaybackEntry { text, is_clause, start, end });
        if self.entries.len() > ECHO_HISTORY_MAX {
            let excess = self.entries.len() - ECHO_HISTORY_MAX;
            self.entries.drain(..excess);
        }
    }

    pub fn interrupt(&mut self, now: f64) {
        for entry in &mut self.entries {
            if entry.start <= now && entry.end > now {
                entry.end = now;
            }
        }
    }

    pub fn prune(&mut self, now: f64) {
        let cutoff = now - ECHO_HISTORY_KEEP_S;
        self.entries.retain(|entry| entry.end >= cutoff);
    }

    pub fn check(&self, text: &str, speech_start: f64, now: f64) -> Option<EchoAction> {
        detect_echo(&self.entries, text, speech_start, now)
    }

    pub fn last_clause_asks_question(&self, now: f64) -> bool {
        self.entries
            .iter()
            .filter(|entry| entry.is_clause && entry.start <= now)
            .max_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(Ordering::Equal))
            .is_some_and(|entry| entry.text.trim_end().ends_with('?'))
    }

    pub fn entries(&self) -> &[PlaybackEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Estimate when the client finishes playing a clip whose first frame was sent at `start`.
pub fn estimated_playback_end(
    start: f64,
    total_samples: usize,
    rate: u32,
    pace_s: f64,
    frame_samples: usize,
) -> f64 {
    if total_samples == 0 || rate == 0 {
        return start + CLIENT_BUFFER_S;
    }
    let duration = total_samples as f64 / f64::from(rate);
    let frame_samples = frame_samples.max(1);
    let frame_duration = frame_samples as f64 / f64::from(rate);
    let frames = total_samples.div_ceil(frame_samples);
    let paced = if frames > 1 && pace_s > 0.0 {
        (frames - 1) as f64 * pace_s + frame_duration
    } else {
        duration
    };
    start + duration.max(paced) + CLIENT_BUFFER_S
}

#[derive(Clone, Debug, PartialEq)]
pub enum EchoAction {
    Drop { matched: String, delay: f64 },
    Strip { text: String, matched: String, delay: f64 },
}

/// Match `text` against entries played around `speech_start` (seconds on the same monotonic clock).
/// The turn is a candidate only when speech started during an entry or within [`ECHO_TAIL_S`] after it ended.
pub fn detect_echo(entries: &[PlaybackEntry], text: &str, speech_start: f64, now: f64) -> Option<EchoAction> {
    let mut qualifying = Vec::new();
    for entry in entries {
        if entry.start <= speech_start && speech_start <= entry.end + ECHO_TAIL_S {
            qualifying.push(entry);
        }
    }
    if qualifying.is_empty() {
        return None;
    }
    let anchor = qualifying
        .into_iter()
        .max_by(|a, b| a.end.partial_cmp(&b.end).unwrap_or(Ordering::Equal))?;
    let delay = speech_start - anchor.end;

    let mut eligible: Vec<&PlaybackEntry> =
        entries.iter().filter(|entry| entry.end + ECHO_TAIL_S >= speech_start && entry.start <= now).collect();
    eligible.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(Ordering::Equal));

    let combined = eligible.iter().map(|entry| entry.text.as_str()).collect::<Vec<_>>().join(" ");
    let played = tokenize(&combined);
    let turn = tokenize(text);
    let turn_n = turn.words.len();
    if turn_n < ECHO_MIN_DROP_WORDS || played.words.is_empty() {
        return None;
    }
    let played_n = played.words.len();

    let mut best_len = 0usize;
    let mut best_start = 0usize;
    let mut full_start = None;
    for start in 0..played_n {
        let limit = turn_n.min(played_n - start);
        let mut len = 0usize;
        while len < limit && words_match(&turn.words[len].norm, &played.words[start + len].norm) {
            len += 1;
        }
        if len == turn_n {
            full_start = Some(start);
            break;
        }
        if len > best_len {
            best_len = len;
            best_start = start;
        }
    }

    if let Some(start) = full_start {
        let matched = matched_text(&played, start, turn_n);
        return Some(EchoAction::Drop { matched, delay });
    }

    if best_len >= ECHO_MIN_PREFIX_WORDS && best_len < turn_n {
        let matched = matched_text(&played, best_start, best_len);
        let first_remaining = &turn.words[best_len];
        let remainder = turn.orig[first_remaining.orig_index..].join(" ");
        let remainder = remainder.trim();
        if !remainder.is_empty() {
            return Some(EchoAction::Strip { text: remainder.to_owned(), matched, delay });
        }
    }
    None
}

#[derive(Clone, Debug)]
struct NormWord {
    norm: String,
    orig_index: usize,
}

#[derive(Clone, Debug)]
struct Tokenized {
    words: Vec<NormWord>,
    orig: Vec<String>,
}

fn tokenize(text: &str) -> Tokenized {
    let orig: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    let mut words = Vec::new();
    for (orig_index, chunk) in orig.iter().enumerate() {
        let mut run = String::new();
        for ch in chunk.chars() {
            let word_char = ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}';
            if word_char {
                run.push(if ch == '\u{2019}' { '\'' } else { ch });
            } else {
                flush_run(&mut run, orig_index, &mut words);
            }
        }
        flush_run(&mut run, orig_index, &mut words);
    }
    Tokenized { words, orig }
}

fn flush_run(run: &mut String, orig_index: usize, words: &mut Vec<NormWord>) {
    if run.is_empty() {
        return;
    }
    let raw = std::mem::take(run);
    let mut word = raw.to_lowercase();
    while word.starts_with('\'') {
        word.remove(0);
    }
    while word.ends_with('\'') {
        word.pop();
    }
    if word.is_empty() {
        return;
    }
    if let Some(parts) = contraction(&word) {
        for part in parts {
            words.push(NormWord { norm: (*part).to_owned(), orig_index });
        }
    } else {
        let norm = if word.contains('\'') { word.chars().filter(|ch| *ch != '\'').collect() } else { word };
        if !norm.is_empty() {
            words.push(NormWord { norm, orig_index });
        }
    }
}

fn contraction(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "i'm" => &["i", "am"],
        "i'll" => &["i", "will"],
        "i've" => &["i", "have"],
        "i'd" => &["i", "would"],
        "you're" => &["you", "are"],
        "you'll" => &["you", "will"],
        "you've" => &["you", "have"],
        "you'd" => &["you", "would"],
        "we're" => &["we", "are"],
        "we'll" => &["we", "will"],
        "we've" => &["we", "have"],
        "we'd" => &["we", "would"],
        "they're" => &["they", "are"],
        "they'll" => &["they", "will"],
        "they've" => &["they", "have"],
        "they'd" => &["they", "would"],
        "he's" => &["he", "is"],
        "she's" => &["she", "is"],
        "it's" => &["it", "is"],
        "that's" => &["that", "is"],
        "there's" => &["there", "is"],
        "here's" => &["here", "is"],
        "what's" => &["what", "is"],
        "who's" => &["who", "is"],
        "where's" => &["where", "is"],
        "when's" => &["when", "is"],
        "why's" => &["why", "is"],
        "how's" => &["how", "is"],
        "let's" => &["let", "us"],
        "don't" => &["do", "not"],
        "doesn't" => &["does", "not"],
        "didn't" => &["did", "not"],
        "isn't" => &["is", "not"],
        "aren't" => &["are", "not"],
        "wasn't" => &["was", "not"],
        "weren't" => &["were", "not"],
        "hasn't" => &["has", "not"],
        "haven't" => &["have", "not"],
        "hadn't" => &["had", "not"],
        "wouldn't" => &["would", "not"],
        "couldn't" => &["could", "not"],
        "shouldn't" => &["should", "not"],
        "mustn't" => &["must", "not"],
        "needn't" => &["need", "not"],
        "can't" => &["cannot"],
        "won't" => &["will", "not"],
        "shan't" => &["shall", "not"],
        "im" => &["i", "am"],
        "ive" => &["i", "have"],
        "youre" => &["you", "are"],
        "youve" => &["you", "have"],
        "youll" => &["you", "will"],
        "theyre" => &["they", "are"],
        "theyve" => &["they", "have"],
        "theyll" => &["they", "will"],
        "weve" => &["we", "have"],
        "whats" => &["what", "is"],
        "thats" => &["that", "is"],
        "theres" => &["there", "is"],
        "heres" => &["here", "is"],
        "dont" => &["do", "not"],
        "doesnt" => &["does", "not"],
        "didnt" => &["did", "not"],
        "isnt" => &["is", "not"],
        "arent" => &["are", "not"],
        "wasnt" => &["was", "not"],
        "werent" => &["were", "not"],
        "hasnt" => &["has", "not"],
        "havent" => &["have", "not"],
        "hadnt" => &["had", "not"],
        "wouldnt" => &["would", "not"],
        "couldnt" => &["could", "not"],
        "shouldnt" => &["should", "not"],
        "mustnt" => &["must", "not"],
        "neednt" => &["need", "not"],
        "cant" => &["cannot"],
        "wont" => &["will", "not"],
        _ => return None,
    })
}

fn words_match(turn: &str, played: &str) -> bool {
    word_similarity(turn, played) + 1e-9 >= ECHO_WORD_SIMILARITY
}

fn word_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let max_len = a.len().max(b.len());
    if max_len == 0 {
        return 1.0;
    }
    let distance = damerau_levenshtein(&a, &b);
    (1.0 - distance as f64 / max_len as f64).max(0.0)
}

fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let rows = a.len() + 1;
    let cols = b.len() + 1;
    let mut matrix = vec![vec![0usize; cols]; rows];
    for (i, row) in matrix.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in matrix[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..rows {
        for j in 1..cols {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut value = (matrix[i - 1][j] + 1).min(matrix[i][j - 1] + 1).min(matrix[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                value = value.min(matrix[i - 2][j - 2] + 1);
            }
            matrix[i][j] = value;
        }
    }
    matrix[a.len()][b.len()]
}

fn matched_text(played: &Tokenized, start: usize, len: usize) -> String {
    let first = played.words[start].orig_index;
    let last = played.words[start + len - 1].orig_index;
    played.orig[first..=last].join(" ").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT_RATE: u32 = 24_000;

    fn entry(text: &str, start: f64, end: f64) -> PlaybackEntry {
        PlaybackEntry { text: text.to_owned(), is_clause: true, start, end }
    }

    #[test]
    fn recorded_case_one_repo_folder_echo_is_dropped() {
        let entries = [entry(
            "I'll check what's in your repos folder and see how things are set up there.",
            46.994,
            51.03,
        )];
        let action = detect_echo(&entries, "folder and see how things are set up there.", 47.48, 50.9);
        match action {
            Some(EchoAction::Drop { matched, delay }) => {
                assert!(matched.contains("folder and see how things are set up there"));
                assert!((delay - (47.48 - 51.03)).abs() < 1e-9);
            }
            other => panic!("expected drop, got {other:?}"),
        }
    }

    #[test]
    fn recorded_case_two_ack_echo_is_dropped() {
        let entries = [entry("Sure, let me check on that.", 52.266, 53.67)];
        let action = detect_echo(&entries, "Let me check on that.", 52.82, 54.4);
        assert!(matches!(action, Some(EchoAction::Drop { .. })), "{action:?}");
    }

    #[test]
    fn recorded_case_three_interrupted_reply_echo_is_dropped() {
        let entries = [entry(
            "No problem, take your time. I'll be here when you're ready with the results.",
            55.192,
            57.30,
        )];
        let action = detect_echo(&entries, "Take your time.", 56.75, 57.30);
        assert!(matches!(action, Some(EchoAction::Drop { .. })), "{action:?}");
    }

    #[test]
    fn one_or_two_word_turns_are_never_dropped() {
        let entries = [entry("Sure, yes, stop, no.", 10.0, 12.0)];
        for text in ["yes", "no", "stop", "yes please", "stop now"] {
            assert_eq!(detect_echo(&entries, text, 11.0, 12.0), None, "{text}");
        }
    }

    #[test]
    fn same_sentence_five_seconds_after_playback_passes() {
        let entries = [entry(
            "I'll check what's in your repos folder and see how things are set up there.",
            10.0,
            13.0,
        )];
        assert_eq!(detect_echo(&entries, "folder and see how things are set up there.", 18.0, 19.0), None);
    }

    #[test]
    fn user_answer_sharing_words_with_question_passes() {
        let entries =
            [entry("Sure!", 5.0, 5.5), entry("Should I check the repos folder and list the contents?", 10.0, 13.0)];
        let action = detect_echo(&entries, "Yes, the repos folder has three projects", 11.0, 12.0);
        assert_eq!(action, None);
    }

    #[test]
    fn echo_followed_by_real_words_keeps_real_words() {
        let entries = [entry(
            "I'll check what's in your repos folder and see how things are set up there.",
            10.0,
            14.0,
        )];
        let action = detect_echo(
            &entries,
            "folder and see how things are set up there, can you open it?",
            11.0,
            13.0,
        );
        match action {
            Some(EchoAction::Strip { text, matched, .. }) => {
                assert_eq!(text, "can you open it?");
                assert!(matched.contains("folder and see how things are set up there"));
            }
            other => panic!("expected strip, got {other:?}"),
        }
    }

    #[test]
    fn three_word_prefix_followed_by_other_words_is_not_stripped() {
        let entries = [entry("Take your time and tell me later.", 10.0, 13.0)];
        assert_eq!(detect_echo(&entries, "Take your time please", 11.0, 12.0), None);
    }

    #[test]
    fn adjacent_clauses_match_across_boundary_and_tolerate_small_stt_errors() {
        let entries = [
            entry("No problem, take your time.", 10.0, 12.0),
            entry("I'll be here when you're ready.", 12.0, 15.0),
        ];
        let action = detect_echo(&entries, "take your time i will be here when youre ready", 11.0, 13.0);
        assert!(matches!(action, Some(EchoAction::Drop { .. })), "{action:?}");
        let noisy = detect_echo(&entries, "no problme take your time", 11.0, 13.0);
        assert!(matches!(noisy, Some(EchoAction::Drop { .. })), "{noisy:?}");
    }

    #[test]
    fn contractions_case_and_punctuation_are_normalized() {
        let entries = [entry("I'll be here, don't worry.", 10.0, 12.0)];
        let action = detect_echo(&entries, "i will BE here; do not worry!", 11.0, 12.5);
        assert!(matches!(action, Some(EchoAction::Drop { .. })), "{action:?}");
    }

    #[test]
    fn history_prunes_old_entries_and_interrupts_active_playback() {
        let mut history = EchoHistory::default();
        history.record("old reply", true, 1.0, 2.0, 2.0);
        history.record("current reply now", true, 10.0, 14.0, 13.0);
        assert_eq!(history.len(), 1);
        assert_eq!(history.entries()[0].text, "current reply now");
        history.interrupt(11.25);
        assert_eq!(history.entries()[0].end, 11.25);
        assert_eq!(
            history.check("current reply now", 11.0, 11.3).map(|a| matches!(a, EchoAction::Drop { .. })),
            Some(true)
        );
    }

    #[test]
    fn latest_clause_question_ignores_ack_clips() {
        let mut history = EchoHistory::default();
        history.record("Ready to delete it?", true, 10.0, 11.0, 10.0);
        assert!(history.last_clause_asks_question(10.5));
        history.record("Sure, let me check on that?", false, 11.0, 12.0, 11.0);
        assert!(history.last_clause_asks_question(11.5));
        history.record("Done.", true, 12.0, 13.0, 12.0);
        assert!(!history.last_clause_asks_question(12.5));
        let mut ack_only = EchoHistory::default();
        ack_only.record("Okay?", false, 10.0, 11.0, 10.0);
        assert!(!ack_only.last_clause_asks_question(10.5));
    }

    #[test]
    fn playback_end_uses_pacing_and_client_buffer() {
        let start = 46.994;
        let end = estimated_playback_end(start, 101 * 960, OUTPUT_RATE, 0.02, 960);
        assert!((end - (start + 4.04 + CLIENT_BUFFER_S)).abs() < 1e-9);
        let slow = estimated_playback_end(start, 10 * 960, OUTPUT_RATE, 0.05, 960);
        assert!((slow - (start + 9.0 * 0.05 + 0.04 + CLIENT_BUFFER_S)).abs() < 1e-9);
    }
}
