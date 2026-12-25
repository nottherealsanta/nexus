//! The English Phonon catalogue and preview sentences.
pub const DEFAULT_VOICE: &str = "default";
pub const VOICES: &[&str] = &[
    "default",
    "Zoey",
    "Juniper",
    "Everly",
    "Harper",
    "Hadley",
    "Delia",
    "Easton",
    "Micah",
    "Trevor",
    "Russell",
    "Preston",
    "Miles",
    "Maeve",
    "Freya",
    "Pippa",
    "Elodie-Rose",
    "Imogen",
    "Lottie",
    "Bryony",
    "Alfie",
    "Hugh",
    "Edwin",
    "Spencer",
    "Toby",
    "Teddy",
];
pub const PREVIEW_SENTENCES: &[&str] = &[
    "Good morning. Your tests passed, and the branch is ready to merge whenever you are.",
    "I found three places that call that function, and only one of them needs to change.",
    "The build finished in forty seconds. Nothing is on fire, which is always a pleasant surprise.",
    "Quick update: the refactor is done, the docs are current, and I left the messy parts alone.",
    "If you could hear a pin drop in this codebase, it would be a very well named pin.",
];
pub fn valid(name: &str) -> bool {
    VOICES.contains(&name)
}
pub fn preview_sentence() -> &'static str {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static FALLBACK: AtomicUsize = AtomicUsize::new(0);
    let mut bytes = [0u8; 8];
    let index = if getrandom::fill(&mut bytes).is_ok() {
        (u64::from_ne_bytes(bytes) as usize) % PREVIEW_SENTENCES.len()
    } else {
        FALLBACK.fetch_add(1, Ordering::Relaxed) % PREVIEW_SENTENCES.len()
    };
    PREVIEW_SENTENCES[index]
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalogue() {
        assert!(valid(DEFAULT_VOICE));
        assert!(valid("Elodie-Rose"));
        assert!(!valid("zoey"));
        assert!(PREVIEW_SENTENCES.contains(&preview_sentence()));
    }
}
