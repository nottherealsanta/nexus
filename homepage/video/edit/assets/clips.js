// Clip map. The one place to swap footage in.
//
// Every video in the scenes carries data-clip="<key>". At mount, the scene asks
// this map for the key: if a path is set, that file replaces the placeholder
// slate and the labelled placeholder card disappears. If it is empty, the card
// stays and names the file the scene is waiting for.
//
// To land a capture: set the key to "assets/clips/<file>.mp4" (and copy the
// file into assets/clips/, which render.sh does for all of ../footage/clips).
// Paths are relative to the project root.

window.NEXUS_CLIPS = {
  // scene 3 — providers
  "03_providers": "assets/clips/03_providers_rune.mp4",
  // scene 5 — self-forking
  "05_fork": "assets/clips/05_fork_rune.mp4",
  // scene 6 — browser + comments (page tab: pin, typed comment, page updates)
  "06_browser": "assets/clips/06_page_comment.mp4",
  // scene 7 — MCP
  "07_mcp": "assets/clips/07_mcp_rune.mp4",
  // scene 8 — skills mid-session
  "08_skills": "assets/clips/08_skills_rune.mp4",
  // scene 9 — montage, one key per feature
  "09_code": "assets/clips/09_code_rune.mp4",
  "09_firecrawl": "assets/clips/06_browser_rune.mp4",
  "09_terminal": "assets/clips/09_terminal_rune.mp4",
  "09_ask": "assets/clips/09_ask_rune.mp4",
  "09_automations": "assets/clips/09_automation_rune.mp4",
  "09_worktrees": "assets/clips/09_worktree_rune.mp4",
  "09_manager": "assets/clips/09_manager_rune.mp4",
  "09_mermaid": "assets/clips/09_mermaid_rune.mp4",
  "09_inspector": "assets/clips/09_inspector_rune.mp4"
};

window.nxApplyClips = function (root) {
  var map = window.NEXUS_CLIPS || {};
  var scope = root || document;
  scope.querySelectorAll("video[data-clip]").forEach(function (v) {
    var src = map[v.getAttribute("data-clip")];
    if (src) {
      v.setAttribute("src", src);
      v.setAttribute("data-has-clip", "");
    }
  });
};
