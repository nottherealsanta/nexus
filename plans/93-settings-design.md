# 93. Settings design refresh

Inspired by the public affectUI settings previews, adapt their calm grouped rows, clear page hierarchy, and complete states to Nexus; do not copy Pro source or represent unsupported account, billing, teams or security features as functional. Rune and TUI remain peers; mobile's existing scope is unchanged.

## Work in progress

- Appearance rows are grouped as **Display**, **Workspace and timeline**, and **Sessions**, with shared group boundaries in interface `57b628f`; the first slice is not a complete settings redesign. Focused tests, the Rune headless Settings test and the Rune library suite (602 passed, 5 ignored) passed on the integrated client commits. Manifest and theme checks pass. The post-integration TUI suite stops on the two previously recorded `zmx_*` scenario failures; the last `scripts/nexus check` stopped on three Core tests (two TUI launcher tests and one background-shell deletion test). Matched screenshot review remains open.
- Rune visual pass landed (nexus-rune `a844477`, user decisions 2026-12-20): floating inset content panel, section headings above rounded cards, compact rail, neutral (not orange) switches app-wide, roomier segmented pickers, one muted dot status style ("Unavailable while Core is offline"), a "Core isn't running" Providers empty state, neutral tool pills. Pixel polish is Rune-only rendering mechanics; shared structure (group descriptions, empty/error states, wording) still goes through the manifest into both clients. Theme picker icons wait for sun/monitor icons in Rune's icon set. Resource chips (kernel, shells, browser tabs) under the composer now open an anchored popover above the chip in both clients (Rune `3e856cf`, TUI `425630e`); `/resources` keeps the centred dialog.
- Reference: [affectUI Preferences](https://www.affectui.com/screens/settings-preferences). Its demo uses a settings rail, a centered page, muted notes and grouped rows. The reference and dark Appearance screenshots were captured and inspected for both clients; they use different viewport sizes, so matched light/dark and narrow/wide comparisons remain open.

## Remaining work

1. Capture matching Rune/TUI Appearance baselines and compare light/dark, wide/narrow, keyboard focus, scrolling and reduced motion. Inspect the currently dirty component checkouts before integration.
2. Inventory settings against the shared manifest and actual wiring, including scope (Core, client, session/project, or subsystem action), loading, disabled, error and save behavior. Keep existing settings and affordances.
3. Review the Appearance slice with the user, then apply the accepted grouping and visual hierarchy to Providers, Agents, Context, Tools, Browser, MCP, Notifications, Manager, Voice, Keybindings and About. Do not add unimplemented demo functionality.
4. Verify credential handling and destructive actions separately; never imply unsupported privacy guarantees. Distinguish defaults for new sessions from settings for existing sessions.
5. For each shared behavioral change, add mock scenarios, test both clients, compare paired screenshots, run the manifest/theme checks and `scripts/nexus check`, and update the relevant docs. Any new mobile scope or client-specific behavior needs user approval.
