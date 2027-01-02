//! The shared clear-yes / clear-no phrase rules used by confirmations and by `last_user_message`.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub const AFFIRMATIVE: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "ok",
    "okay",
    "approve",
    "approved",
    "allow",
    "accept",
    "proceed",
    "fine",
    "ahead",
    "confirm",
    "affirmative",
    "ja",
    "jawohl",
    "klar",
    "gerne",
    "einverstanden",
    "si",
    "vale",
    "claro",
    "seguro",
    "adelante",
    "hecho",
    "oui",
    "ouais",
    "accord",
    "bien",
    "entendu",
    "parfait",
    "certo",
    "bene",
    "sim",
    "pode",
    "beleza",
    "ta",
    "graag",
    "akkoord",
    "prima",
    "zeker",
    "garna",
    "absolut",
    "gjerne",
    "tak",
    "jasne",
    "dobrze",
    "ano",
    "jiste",
    "da",
    "да",
    "хорошо",
    "ладно",
    "добре",
    "hai",
    "はい",
    "ええ",
    "好",
    "好的",
    "是",
    "可以",
    "行",
    "네",
    "예",
    "좋아",
    "نعم",
    "evet",
    "tamam",
    "olur",
    "כן",
    "ναι",
    "ενταξει",
    "vang",
    "duoc",
];
pub const NEGATIVE: &[&str] = &[
    "no",
    "nope",
    "not",
    "dont",
    "don",
    "never",
    "deny",
    "denied",
    "stop",
    "cancel",
    "wait",
    "refuse",
    "reject",
    "nein",
    "nicht",
    "kein",
    "keine",
    "abbrechen",
    "stopp",
    "warte",
    "nunca",
    "cancela",
    "espera",
    "non",
    "jamais",
    "annule",
    "attends",
    "mai",
    "annulla",
    "aspetta",
    "nao",
    "nee",
    "niet",
    "annuleer",
    "wacht",
    "nie",
    "anuluj",
    "czekaj",
    "ne",
    "zrus",
    "pockej",
    "нет",
    "не",
    "отмена",
    "стоп",
    "ni",
    "ні",
    "iie",
    "いいえ",
    "だめ",
    "不",
    "不要",
    "不行",
    "取消",
    "아니",
    "아니요",
    "취소",
    "لا",
    "hayir",
    "iptal",
    "לא",
    "οχι",
    "nej",
    "ikke",
    "avbryt",
];
pub const FILLER: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "ok",
    "okay",
    "approve",
    "approved",
    "allow",
    "accept",
    "proceed",
    "fine",
    "ahead",
    "confirm",
    "affirmative",
    "no",
    "nope",
    "not",
    "dont",
    "don",
    "never",
    "deny",
    "denied",
    "stop",
    "cancel",
    "wait",
    "refuse",
    "reject",
    "do",
    "it",
    "that",
    "one",
    "the",
    "this",
    "and",
    "then",
    "just",
    "i",
    "say",
    "said",
    "so",
    "well",
    "uh",
    "um",
    "thanks",
    "thank",
    "you",
    "can",
    "a",
    "go",
    "please",
    "t",
];

/// Words that may follow an affirmative in a plain yes answer ("ja, mach das", "si, por favor",
/// "ok do it") without turning it into a different answer like "Yes, London".
pub const YES_TRAILERS: &[&str] = &[
    "mach",
    "machen",
    "das",
    "es",
    "jetzt",
    "mal",
    "bitte",
    "los",
    "tun",
    "haz",
    "hazlo",
    "lo",
    "la",
    "por",
    "favor",
    "eso",
    "ahora",
    "fais",
    "le",
    "les",
    "vas",
    "y",
    "plait",
    "d",
    "fallo",
    "fai",
    "per",
    "favore",
    "ora",
    "faca",
    "faz",
    "isso",
    "doe",
    "het",
    "maar",
    "nu",
    "alsjeblieft",
    "zrob",
    "to",
    "prosze",
    "teraz",
    "сделай",
    "сделаи",
    "это",
    "пожалуйста",
    "пожалуиста",
    "давай",
    "даваи",
    "сейчас",
    "сеичас",
    "yap",
    "lutfen",
    "simdi",
    "请",
    "吧",
    "现在",
    "해",
    "주세요",
    "요",
    "onegaishimasu",
    "kudasai",
];

fn fold(text: &str) -> String {
    let plain: String =
        text.nfkd().filter(|c| !is_combining_mark(*c) || !has_combining_class(*c)).collect();
    caseless::default_case_fold_str(&plain)
}

fn has_combining_class(c: char) -> bool {
    unicode_normalization::char::canonical_combining_class(c) != 0
}

pub fn tokens(text: Option<&str>) -> Vec<String> {
    static WORDS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").ok());
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Vec::new() };
    let mut split = String::with_capacity(text.len());
    let mut previous = ' ';
    for c in text.chars() {
        if c.is_ascii_uppercase() && (previous.is_ascii_lowercase() || previous.is_ascii_digit()) {
            split.push(' ');
        }
        split.push(c);
        previous = c;
    }
    let folded = fold(&split);
    WORDS.as_ref().map(|w| w.find_iter(&folded).map(|m| m.as_str().to_owned()).collect()).unwrap_or_default()
}

fn yes_tail(word: &str) -> bool {
    FILLER.contains(&word) || YES_TRAILERS.contains(&word) || AFFIRMATIVE.contains(&word) || word == "s"
}

fn yes_trigger(word: &str) -> bool {
    matches!(
        word,
        "delete"
            | "remove"
            | "run"
            | "push"
            | "send"
            | "write"
            | "edit"
            | "start"
            | "stop"
            | "open"
            | "close"
            | "place"
            | "pay"
            | "buy"
            | "book"
            | "order"
            | "create"
            | "update"
            | "share"
            | "publish"
            | "deploy"
            | "call"
            | "schedule"
            | "set"
            | "change"
    ) || (yes_tail(word)
        && !matches!(
            word,
            "please" | "thanks" | "thank" | "you" | "i" | "can" | "say" | "said" | "so" | "well" | "uh" | "um"
                | "a" | "the" | "to"
        ))
}

/// The existing yes/no-negation rule used for approvals and confirmations. A yes inside a longer
/// answer counts only at its start or when the answer is just the yes phrase.
pub fn clear_yes(heard: &str) -> bool {
    let words = tokens(Some(heard));
    if words.is_empty() || words.iter().any(|w| NEGATIVE.contains(&w.as_str())) {
        return false;
    }
    let has_yes = words.iter().any(|w| AFFIRMATIVE.contains(&w.as_str()))
        || (words.iter().any(|w| w == "do") && words.iter().any(|w| w == "it"));
    if !has_yes {
        return false;
    }
    let starts_yes = AFFIRMATIVE.contains(&words[0].as_str())
        || words.first().is_some_and(|w| w == "do") && words.get(1).is_some_and(|w| w == "it");
    let tail: Vec<&String> = words.iter().skip(if words[0] == "do" { 2 } else { 1 }).collect();
    if starts_yes
        && (tail.iter().all(|word| yes_tail(word))
            || (tail.len() > 1 && tail.iter().any(|word| yes_trigger(word))))
    {
        return true;
    }
    words.iter().all(|word| yes_tail(word))
}

/// A clear no under the same rule, without a clear yes.
pub fn clear_no(heard: &str) -> bool {
    let words: Vec<String> = tokens(Some(heard));
    let negative = words.iter().any(|w| NEGATIVE.contains(&w.as_str()));
    negative && !clear_yes(heard)
}

const THANKS: &[&str] = &[
    "thanks", "thank", "thx", "ty", "cheers", "appreciate", "appreciated", "danke", "merci", "gracias",
    "obrigado", "obrigada", "grazie", "spasibo", "спасибо", "谢谢", "多谢", "thankyou", "ありがとう",
    "شكرا", "takk", "bedankt", "dankie",
];

const THANKS_FILLERS: &[&str] = &[
    "a", "ok", "okay", "lot", "so", "much", "very", "for", "that", "the", "it", "you", "again", "mate",
    "friend", "all",
];

/// Whether the words are only a short thanks ("thanks", "thank you so much", "thanks a lot").
pub fn only_thanks(heard: &str) -> bool {
    let words = tokens(Some(heard));
    !words.is_empty()
        && words.iter().any(|w| THANKS.contains(&w.as_str()))
        && words.iter().all(|w| THANKS.contains(&w.as_str()) || THANKS_FILLERS.contains(&w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_yes_and_no_keep_the_existing_phrase_rules() {
        for yes in ["yes", "yes please", "ja, mach das", "ok do it", "Yes, delete it"] {
            assert!(clear_yes(yes), "{yes}");
        }
        for not in ["Yes, London", "no", "yes, thanks but no", "delete it"] {
            assert!(!clear_yes(not), "{not}");
        }
        assert!(clear_no("no"));
        assert!(clear_no("no thanks"));
        assert!(!clear_no("yes"));
    }

    #[test]
    fn only_thanks_accepts_the_short_list_and_nothing_else() {
        for thanks in ["thanks", "Thank you!", "thanks a lot", "ok thanks"] {
            assert!(only_thanks(thanks), "{thanks}");
        }
        for other in ["thank you for deleting it", "you", "no"] {
            assert!(!only_thanks(other), "{other}");
        }
    }
}
