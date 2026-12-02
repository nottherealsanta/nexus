# New-session tab return — 2026-12-02

- NSH `layout-ui.test.tsx`: 30/30 passed; final focused empty-new-tab regression also passed after the final selection guard adjustment.
- TUI `cargo test --test layout_tabs`: 33/33 passed.
- NSH `npm run build` and TUI `cargo build`: passed.
- `git diff --check`: passed. Targeted rustfmt check for `src/app/tabs.rs` and `tests/layout_tabs.rs`: passed. Whole-crate `cargo fmt --check` reports pre-existing formatting differences outside this change.
- Seeded browser check `nexus-nsh/e2e/tab-return.mjs`: passed using installed Chrome, no provider calls. Screenshots show the empty new tab, then the restored populated conversation with New session still present.
- TUI real-shell frame: `tui-return.txt` / `.svg`, same seeded Core and populated conversation after New session → session picker → All scenarios. Direct tab clicks and independent drafts are covered by the regression test. The scratch Core emitted an unrelated recorder-startup 503 banner in the TUI frame.

Scope: retain an opened empty New session tab while switching tabs and restore the actual selected session, not only its highlight. No phone change. Other work already present in the checkout was left intact.
