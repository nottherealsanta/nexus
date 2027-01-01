//! The Manager's system prompt, split into a common part and one part per toolbox.
//!
//! Nex's prompt is the original `prompt.txt`, byte for byte: the parts for its toolboxes, joined in order, are that
//! text (a test checks it). Another General agent gets its own intro and character, the common rules, and only the
//! parts of its own toolboxes. The text is a file next to the source; the tests in `tests/` compare Nex's prompt with
//! the Python prompt.

use crate::general::GeneralAgent;

/// Ordered prompt chunks: the toolbox whose agent gets the chunk (`basics` is the common part, `nex` is Nex's own
/// intro) and the text. Joining every chunk for Nex equals [`PROMPT`] byte for byte.
pub const CHUNKS: &[(&str, &str)] = &[
    ("nex", include_str!("prompt_parts/01_nex.txt")),
    ("basics", include_str!("prompt_parts/02_basics.txt")),
    ("sessions", include_str!("prompt_parts/03_sessions.txt")),
    ("basics", include_str!("prompt_parts/04_basics.txt")),
    ("sessions", include_str!("prompt_parts/05_sessions.txt")),
    ("basics", include_str!("prompt_parts/06_basics.txt")),
    ("sessions", include_str!("prompt_parts/07_sessions.txt")),
    ("basics", include_str!("prompt_parts/08_basics.txt")),
    ("web", include_str!("prompt_parts/09_web.txt")),
    ("basics", include_str!("prompt_parts/10_basics.txt")),
    ("computer", include_str!("prompt_parts/11_computer.txt")),
    ("sessions", include_str!("prompt_parts/11b_sessions.txt")),
    ("computer", include_str!("prompt_parts/11c_computer.txt")),
    ("basics", include_str!("prompt_parts/11d_basics.txt")),
    ("computer", include_str!("prompt_parts/11e_computer.txt")),
    ("sessions", include_str!("prompt_parts/11f_sessions.txt")),
    ("basics", include_str!("prompt_parts/12_basics.txt")),
    ("computer", include_str!("prompt_parts/13_computer.txt")),
    ("basics", include_str!("prompt_parts/14_basics.txt")),
    ("sessions", include_str!("prompt_parts/14b_sessions.txt")),
    ("screen", include_str!("prompt_parts/14c_screen.txt")),
    ("web", include_str!("prompt_parts/14d_web.txt")),
    ("browser", include_str!("prompt_parts/14e_browser.txt")),
    ("browser", include_str!("prompt_parts/15_browser.txt")),
    ("computer", include_str!("prompt_parts/16_computer.txt")),
    ("basics", include_str!("prompt_parts/17_basics.txt")),
    ("sessions", include_str!("prompt_parts/18_sessions.txt")),
    ("screen", include_str!("prompt_parts/18b_screen.txt")),
    ("sessions", include_str!("prompt_parts/18c_sessions.txt")),
    ("screen", include_str!("prompt_parts/18d_screen.txt")),
    ("sessions", include_str!("prompt_parts/18e_sessions.txt")),
    ("web", include_str!("prompt_parts/18f_web.txt")),
    ("screen", include_str!("prompt_parts/19_screen.txt")),
    ("basics", include_str!("prompt_parts/20_basics.txt")),
    ("sessions", include_str!("prompt_parts/21_sessions.txt")),
    ("basics", include_str!("prompt_parts/22_basics.txt")),
    ("sessions", include_str!("prompt_parts/23_sessions.txt")),
    ("basics", include_str!("prompt_parts/24_basics.txt")),
    ("sessions", include_str!("prompt_parts/25_sessions.txt")),
    ("basics", include_str!("prompt_parts/26_basics.txt")),
    ("sessions", include_str!("prompt_parts/27_sessions.txt")),
    ("basics", include_str!("prompt_parts/28_basics.txt")),
    ("screen", include_str!("prompt_parts/29_screen.txt")),
];

pub const PROMPT: &str = concat!(
    include_str!("prompt_parts/01_nex.txt"),
    include_str!("prompt_parts/02_basics.txt"),
    include_str!("prompt_parts/03_sessions.txt"),
    include_str!("prompt_parts/04_basics.txt"),
    include_str!("prompt_parts/05_sessions.txt"),
    include_str!("prompt_parts/06_basics.txt"),
    include_str!("prompt_parts/07_sessions.txt"),
    include_str!("prompt_parts/08_basics.txt"),
    include_str!("prompt_parts/09_web.txt"),
    include_str!("prompt_parts/10_basics.txt"),
    include_str!("prompt_parts/11_computer.txt"),
    include_str!("prompt_parts/11b_sessions.txt"),
    include_str!("prompt_parts/11c_computer.txt"),
    include_str!("prompt_parts/11d_basics.txt"),
    include_str!("prompt_parts/11e_computer.txt"),
    include_str!("prompt_parts/11f_sessions.txt"),
    include_str!("prompt_parts/12_basics.txt"),
    include_str!("prompt_parts/13_computer.txt"),
    include_str!("prompt_parts/14_basics.txt"),
    include_str!("prompt_parts/14b_sessions.txt"),
    include_str!("prompt_parts/14c_screen.txt"),
    include_str!("prompt_parts/14d_web.txt"),
    include_str!("prompt_parts/14e_browser.txt"),
    include_str!("prompt_parts/15_browser.txt"),
    include_str!("prompt_parts/16_computer.txt"),
    include_str!("prompt_parts/17_basics.txt"),
    include_str!("prompt_parts/18_sessions.txt"),
    include_str!("prompt_parts/18b_screen.txt"),
    include_str!("prompt_parts/18c_sessions.txt"),
    include_str!("prompt_parts/18d_screen.txt"),
    include_str!("prompt_parts/18e_sessions.txt"),
    include_str!("prompt_parts/18f_web.txt"),
    include_str!("prompt_parts/19_screen.txt"),
    include_str!("prompt_parts/20_basics.txt"),
    include_str!("prompt_parts/21_sessions.txt"),
    include_str!("prompt_parts/22_basics.txt"),
    include_str!("prompt_parts/23_sessions.txt"),
    include_str!("prompt_parts/24_basics.txt"),
    include_str!("prompt_parts/25_sessions.txt"),
    include_str!("prompt_parts/26_basics.txt"),
    include_str!("prompt_parts/27_sessions.txt"),
    include_str!("prompt_parts/28_basics.txt"),
    include_str!("prompt_parts/29_screen.txt"),
);

fn selected(label: &str, toolboxes: &[String], nex_intro: bool) -> bool {
    if label == "nex" {
        return nex_intro;
    }
    label == crate::toolboxes::BASICS || toolboxes.iter().any(|toolbox| toolbox == label)
}

/// Join the chunks selected for `toolboxes` (and Nex's intro when `nex_intro`), in their original order.
pub fn join_parts(nex_intro: bool, toolboxes: &[String]) -> String {
    CHUNKS
        .iter()
        .filter(|(label, _)| selected(label, toolboxes, nex_intro))
        .map(|(_, text)| *text)
        .collect()
}

/// The frozen system prompt of a new conversation with `agent`.
pub fn prompt_for_agent(agent: &GeneralAgent) -> String {
    if agent.id == "nex" {
        return join_parts(true, &agent.toolboxes);
    }
    let mut out = format!("You are {}, in Nexus: {}.\n\n", agent.name, agent.description);
    out.push_str(&crate::general::character_text(&agent.body));
    out.push_str("\n\n");
    out.push_str(&join_parts(false, &agent.toolboxes));
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(data: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn nex_prompt_is_the_joined_parts_byte_for_byte() {
        let nex = crate::general::builtin_nex();
        assert_eq!(join_parts(true, &nex.toolboxes), PROMPT);
        assert_eq!(prompt_for_agent(&nex), PROMPT);
        // sha256 of `prompt.txt` at 2b589f6, the commit before named agents ran several services.
        assert_eq!(
            sha256_hex(PROMPT.as_bytes()),
            "fe36303ddd8f3d48eb224d6d0fcebb4f344063c074784d4ddad1e6c422ec113f"
        );
    }

    fn agent_with(id: &str, toolboxes: &str) -> GeneralAgent {
        let text = format!(
            "---\nname: Test\ndescription: A test agent\ntoolboxes: [{toolboxes}]\n---\nA test body.\n"
        );
        crate::general::parse_agent_text(id, "test", text.as_bytes()).expect("test agent")
    }

    #[test]
    fn a_toolbox_part_mentions_only_its_own_tools() {
        let coder = prompt_for_agent(&agent_with("coder", "computer"));
        assert!(coder.contains("bash") && coder.contains("code") && coder.contains("skill"));
        assert!(
            !coder.contains("start_session")
                && !coder.contains("project_brief")
                && !coder.contains("web_search")
                && !coder.contains("browser_exec")
                && !coder.contains("open_website")
                && !coder.contains("current_view")
        );
        let sessioner = prompt_for_agent(&agent_with("sessioner", "sessions"));
        assert!(sessioner.contains("start_session") && sessioner.contains("overview"));
        assert!(
            !sessioner.contains("bash")
                && !sessioner.contains("web_search")
                && !sessioner.contains("browser_exec")
                && !sessioner.contains("open_website")
                && !sessioner.contains("current_view")
        );
        let screen = prompt_for_agent(&agent_with("screen", "screen"));
        assert!(screen.contains("show") && screen.contains("open_website") && screen.contains("current_view"));
        assert!(!screen.contains("start_session") && !screen.contains("web_search") && !screen.contains("bash"));
        let web = prompt_for_agent(&agent_with("web", "web"));
        assert!(web.contains("web_search") && web.contains("web_fetch"));
        assert!(!web.contains("browser_exec") && !web.contains("start_session"));
    }

    #[test]
    fn another_agent_gets_its_intro_character_and_only_its_toolboxes() {
        let annie = crate::general::builtin_agent("annie").unwrap();
        let prompt = prompt_for_agent(&annie);
        assert!(prompt.starts_with("You are Annie, in Nexus: Everyday things: where you are, cabs, food, meetings, questions.\n\n"));
        assert!(prompt.contains(&crate::general::character_text(&annie.body)));
        assert!(!prompt.contains("You are Nex"));
        assert!(!prompt.contains("start_session") && !prompt.contains("bash") && !prompt.contains("show a card"));
        assert!(prompt.contains("web_search") && prompt.contains("browser_exec"));
        assert!(prompt.contains("Everything that comes from a session"));
    }
}
