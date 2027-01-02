//! Which toolbox (or the basics every agent has) each tool belongs to.
//!
//! One table for the whole crate: a tool definition in none of these lists is a bug, and a call to a tool outside
//! an agent's toolboxes is refused when it runs, including a nested call inside `code`.

pub const BASICS: &str = "basics";
/// Voice progress belongs to Nex alone: only Nex opens a voice call and can call `report_progress`.
pub const VOICE: &str = "voice";

/// `start_recording` sits with `sessions`: it records a meeting or a session on the user's machine, and there is no
/// recorder toolbox yet.
pub const TOOLBOX_TOOLS: &[(&str, &str)] = &[
    ("remember", BASICS),
    ("forget", BASICS),
    ("read_soul", BASICS),
    ("edit_soul", BASICS),
    ("run_confirmed", BASICS),
    ("ask_agent", BASICS),
    ("report_progress", VOICE),
    ("skill", BASICS),
    ("routine", BASICS),
    ("project_brief", "sessions"),
    ("overview", "sessions"),
    ("find_sessions", "sessions"),
    ("session_status", "sessions"),
    ("read_session", "sessions"),
    ("search_conversations", "sessions"),
    ("start_session", "sessions"),
    ("send_to_session", "sessions"),
    ("answer_question", "sessions"),
    ("decide_approval", "sessions"),
    ("interrupt_session", "sessions"),
    ("archive_session", "sessions"),
    ("unarchive_session", "sessions"),
    ("start_recording", "sessions"),
    ("read", "computer"),
    ("grep", "computer"),
    ("glob", "computer"),
    ("bash", "computer"),
    ("bash_output", "computer"),
    ("bash_kill", "computer"),
    ("edit", "computer"),
    ("patch", "computer"),
    ("write", "computer"),
    ("code", "computer"),
    ("web_search", "web"),
    ("web_fetch", "web"),
    ("weather", "location"),
    ("browser_exec", "browser"),
    ("browser_screenshot", "browser"),
    ("mcp_tool_search", "connections"),
    ("mcp_call", "connections"),
    ("whatsapp_chats", "whatsapp"),
    ("read_whatsapp", "whatsapp"),
    ("answer_report", "whatsapp"),
    ("show", "screen"),
    ("clear_stage", "screen"),
    ("navigate", "screen"),
    ("open_website", "screen"),
    ("open_project", "screen"),
    ("open_session", "screen"),
    ("current_view", "screen"),
];

/// The toolbox a tool belongs to, or `None` when it is in no toolbox and no basics.
pub fn toolbox_of(tool: &str) -> Option<&'static str> {
    TOOLBOX_TOOLS.iter().find(|(name, _)| *name == tool).map(|(_, toolbox)| *toolbox)
}

/// Whether `agent_id` with `toolboxes` may use `tool`: basics always, voice only for Nex, a listed toolbox's
/// tools when listed.
pub fn allows(agent_id: &str, toolboxes: &[String], tool: &str) -> bool {
    match toolbox_of(tool) {
        Some(BASICS) => true,
        Some(VOICE) => agent_id == "nex",
        Some(toolbox) => toolboxes.iter().any(|item| item == toolbox),
        None => false,
    }
}

/// Every tool name allowed for `agent_id` with `toolboxes`.
pub fn allowed(agent_id: &str, toolboxes: &[String]) -> Vec<&'static str> {
    TOOLBOX_TOOLS
        .iter()
        .filter(|(name, _)| allows(agent_id, toolboxes, name))
        .map(|(name, _)| *name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_definition_belongs_to_exactly_one_toolbox_or_the_basics() {
        let names: Vec<String> = crate::definitions::definitions()
            .into_iter()
            .chain(crate::tools::mcp_definitions(""))
            .filter_map(|definition| definition.get("name").and_then(serde_json::Value::as_str).map(str::to_owned))
            .collect();
        assert!(!names.is_empty());
        for name in &names {
            assert!(toolbox_of(name).is_some(), "tool {name} is in no toolbox and not in the basics");
        }
        for (name, _) in TOOLBOX_TOOLS {
            assert_eq!(
                TOOLBOX_TOOLS.iter().filter(|(other, _)| other == name).count(),
                1,
                "tool {name} is listed more than once"
            );
        }
        let nex = crate::general::builtin_nex();
        let filtered =
            crate::definitions::definitions_for_agent(&serde_json::Map::new(), "nex", &nex.toolboxes);
        let names_of = |items: Vec<serde_json::Value>| -> Vec<String> {
            items
                .into_iter()
                .filter_map(|d| d.get("name").and_then(serde_json::Value::as_str).map(str::to_owned))
                .collect()
        };
        let all = names_of(crate::definitions::definitions());
        for name in &all {
            if toolbox_of(name) == Some("whatsapp") {
                assert!(!allows("nex", &nex.toolboxes, name), "Nex must not get WhatsApp tool {name}");
            } else if name == "weather" {
                assert!(!allows("nex", &nex.toolboxes, name), "Nex must not get the location-only weather tool");
            } else {
                assert!(allows("nex", &nex.toolboxes, name), "Nex's toolboxes miss {name}");
            }
        }
        let annie = crate::general::builtin_agent("annie").unwrap();
        let knuth = crate::general::builtin_agent("knuth").unwrap();
        assert!(allows("annie", &annie.toolboxes, "weather"), "Annie has the weather tool");
        assert!(!allows("knuth", &knuth.toolboxes, "weather"), "Knuth does not have the weather tool");
        let annie = allows(
            "annie",
            &["web".to_owned(), "browser".to_owned(), "connections".to_owned()],
            "web_search",
        );
        assert!(
            annie
                && allows("annie", &[], "remember")
                && !allows("annie", &[], "bash")
                && !allows("annie", &["web".to_owned()], "start_session")
        );
        assert!(allows("nex", &[], "report_progress"));
        assert!(!allows("annie", &[], "report_progress"));
        assert_eq!(toolbox_of("report_progress"), Some(VOICE));
        // Nex's filtered definitions are the full catalog minus the WhatsApp-only tools, in order.
        let items = serde_json::Map::new();
        let expected: Vec<serde_json::Value> = crate::definitions::definitions_for(&items)
            .into_iter()
            .filter(|definition| {
                definition
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| allows("nex", &nex.toolboxes, name))
            })
            .collect();
        assert_eq!(
            serde_json::to_string(&filtered).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
    }

    #[test]
    fn nex_definitions_keep_every_other_catalog_tool_byte_for_byte() {
        let nex = crate::general::builtin_nex();
        let items = serde_json::Map::new();
        let filtered = crate::definitions::definitions_for_agent(&items, "nex", &nex.toolboxes);
        let expected: Vec<serde_json::Value> = crate::definitions::definitions_for(&items)
            .into_iter()
            .filter(|definition| {
                definition
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| allows("nex", &nex.toolboxes, name))
            })
            .collect();
        assert_eq!(
            serde_json::to_string(&filtered).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
    }
}
