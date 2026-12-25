//! The Python that runs inside browser-use, byte for byte as `browser.py` has it (the files in `snippets/` are
//! written by `tests/fixtures/generate.py`), and the marks its output carries.

pub const TAB_MARK: &str = "NEXUS-TABS ";
pub const SHOT_MARK: &str = "NEXUS-SHOT ";
pub const PINS_MARK: &str = "NEXUS-PINS ";
pub const ACTIVITY_MARK: &str = "NEXUS-ACTIVITY ";
pub const TRACKED_MARK: &str = "NEXUS-TRACKED ";
pub const EMULATION_RESET_MARK: &str = "NEXUS-EMULATION ";
pub const SHOT_WIDTH: u32 = 1280;

pub const LIST_TABS: &str = include_str!("snippets/list_tabs");
/// Wraps the namespace's `switch_tab` once: it refuses tabs of other working sessions and records pins.
pub const GUARD: &str = include_str!("snippets/guard");
/// The agent overlay (plan 62.4): wraps the pointer and typing helpers.
pub const POINTER: &str = include_str!("snippets/pointer");
pub const PINS: &str = include_str!("snippets/pins");
pub const ACTIVITY: &str = include_str!("snippets/activity");
pub const TRACKED_EMULATION: &str = include_str!("snippets/tracked_emulation");
pub const STOP_PHONE_DAEMON: &str = include_str!("snippets/stop_phone_daemon");
pub const PHONE_HELPERS: &str = include_str!("snippets/phone_helpers");
pub const PHONE_CONFIG: &str = include_str!("snippets/phone_config");
pub const RESET_EMULATION: &str = include_str!("snippets/reset_emulation");
pub const CLOSE_TABS: &str = include_str!("snippets/close_tabs");
pub const ENSURE_PAGE: &str = include_str!("snippets/ensure_page");
pub const FRONT_TAB: &str = include_str!("snippets/front_tab");
pub const SHOT_TAB: &str = include_str!("snippets/shot_tab");
pub const OVERLAY_EVENT: &str = include_str!("snippets/overlay_event");

pub const EMULATION_SETTERS: [&str; 4] = [
    "Emulation.setDeviceMetricsOverride",
    "Emulation.setTouchEmulationEnabled",
    "Emulation.setEmulatedMedia",
    "Emulation.setSafeAreaInsetsOverride",
];

use nx_base::compat::py_repr;

use crate::py;

fn list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|i| py_repr(i)).collect::<Vec<_>>().join(", "))
}

fn flag(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

pub fn guard(blocked: &[String], nexus: bool, headless: bool, app: &str) -> String {
    let setters = format!("({})", EMULATION_SETTERS.map(py_repr).join(", "));
    py::format(
        GUARD,
        &[
            ("blocked", &list(blocked)),
            ("setters", &setters),
            ("nexus", flag(nexus)),
            ("headless", flag(headless)),
            ("app", &py_repr(app)),
        ],
    )
}

pub fn close_tabs(ids: &[String]) -> String {
    py::format(CLOSE_TABS, &[("ids", &list(ids))])
}

pub fn front_tab(id: &str) -> String {
    py::format(FRONT_TAB, &[("id", &py_repr(id))])
}

pub fn shot_tab(id: &str) -> String {
    py::format(SHOT_TAB, &[("id", &py_repr(id)), ("width", &SHOT_WIDTH.to_string())])
}

pub fn stop_phone_daemon(daemon: &str) -> String {
    py::percent(STOP_PHONE_DAEMON, &[&py_repr(daemon)])
}

pub fn phone_config(session: &str, daemon: &str, url: &str, visible: &str) -> String {
    let config = format!(
        "{{'session': {}, 'daemon': {}, 'url': {}, 'visible': {}}}",
        py_repr(session),
        py_repr(daemon),
        py_repr(url),
        py_repr(visible)
    );
    py::percent(PHONE_CONFIG, &[&config, &py_repr(session)])
}

pub fn reset_emulation(target: &str) -> String {
    py::percent(RESET_EMULATION, &[&py_repr(target)])
}

pub fn overlay(hidden: bool) -> String {
    py::percent(OVERLAY_EVENT, &[if hidden { "hide" } else { "show" }])
}

/// Route browser-use's helpers back to the visible browser for one of Core's own snippets.
pub fn visible_sync(daemon: &str) -> String {
    let name = py_repr(daemon);
    format!(
        "try:\n    from browser_use import harness_cloud\n    harness_cloud.route({name}, globals())\n\
         except Exception:\n    try:\n        from browser_harness import admin, helpers\n\
         \x20       admin.NAME = helpers.NAME = {name}\n        import os\n\
         \x20       os.environ['BU_NAME'] = {name}\n    except Exception:\n        pass\n"
    )
}

pub fn open_user_tab(url: &str) -> String {
    let marker = py_repr(USER_TAB_MARK);
    format!(
        "def _nexus_open_user_tab():\n    before = {{t['targetId']: t.get('url', '') for t in \
         cdp('Target.getTargets')['targetInfos'] if t.get('type') == 'page'}}\n    new_tab({})\n    after = [t for t in \
         cdp('Target.getTargets')['targetInfos'] if t.get('type') == 'page' and (t['targetId'] not in before or \
         before[t['targetId']] != t.get('url', ''))]\n    print({marker} + (after[-1]['targetId'] if after else ''))\n\
         _nexus_open_user_tab()\ndel _nexus_open_user_tab",
        py_repr(url)
    )
}

pub const USER_TAB_MARK: &str = "NEXUS-USER-TAB ";
