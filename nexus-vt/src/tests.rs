//! Emulator tests over known byte streams: colours, wide graphemes, screens,
//! reset, scrollback, cursor motion, resize, selection and input encoding.

use crate::*;

fn vt(cols: u16, rows: u16) -> VtCore {
    VtCore::new(cols, rows, 100, TerminalTheme::opencode_dark()).expect("terminal")
}

fn feed(core: &mut VtCore, text: &str) {
    core.feed(text.as_bytes());
}

#[test]
fn sgr_colours_16_256_truecolor() {
    let theme = TerminalTheme::opencode_dark();
    let mut core = vt(40, 4);
    feed(
        &mut core,
        "\x1b[31mA\x1b[38;5;196mB\x1b[38;2;10;20;30mC\x1b[0mD",
    );
    let snap = core.snapshot();
    let cells = &snap.screen_rows[0].cells;
    assert_eq!(cells[0].grapheme.as_str(), "A");
    assert_eq!(cells[0].fg, theme.ansi_base[1]);
    assert_eq!(cells[1].grapheme.as_str(), "B");
    assert_eq!(cells[1].fg, Rgb::new(255, 0, 0));
    assert_eq!(cells[2].grapheme.as_str(), "C");
    assert_eq!(cells[2].fg, Rgb::new(10, 20, 30));
    assert_eq!(cells[3].grapheme.as_str(), "D");
    assert_eq!(cells[3].fg, theme.fg);
}

#[test]
fn sgr_256_cube_and_grey_ramp() {
    let mut core = vt(20, 2);
    feed(&mut core, "\x1b[38;5;196mR\x1b[38;5;232mG\x1b[38;5;255mW");
    let snap = core.snapshot();
    let cells = &snap.screen_rows[0].cells;
    assert_eq!(cells[0].fg, Rgb::new(255, 0, 0));
    assert_eq!(cells[1].fg, Rgb::new(8, 8, 8));
    assert_eq!(cells[2].fg, Rgb::new(238, 238, 238));
}

#[test]
fn wide_characters_and_emoji_graphemes() {
    let mut core = vt(20, 3);
    feed(&mut core, "A界B👨\u{200d}👩\u{200d}👧\u{200d}👦");
    let snap = core.snapshot();
    let row = &snap.screen_rows[0];
    assert_eq!(row.trimmed_text(), "A界B👨\u{200d}👩\u{200d}👧\u{200d}👦");
    assert_eq!(row.cells[0].width, 1);
    assert_eq!(row.cells[1].grapheme.as_str(), "界");
    assert_eq!(row.cells[1].width, 2);
    assert!(row.cells[1].flags.contains(CellFlags::WIDE));
    assert!(row.cells[2].flags.contains(CellFlags::WIDE_SPACER_TAIL));
    assert_eq!(row.cells[3].grapheme.as_str(), "B");
    assert_eq!(row.cells[4].width, 2);
}

#[test]
fn alternate_screen_enter_and_exit() {
    let mut core = vt(20, 4);
    feed(&mut core, "main");
    let main = core.snapshot();
    assert!(!main.alt_screen);
    assert_eq!(main.line_text(0), "main");

    feed(&mut core, "\x1b[?1049h\x1b[H");
    feed(&mut core, "alt");
    let alt = core.snapshot();
    assert!(alt.alt_screen);
    assert_eq!(alt.line_text(0), "alt");

    feed(&mut core, "\x1b[?1049l");
    let back = core.snapshot();
    assert!(!back.alt_screen);
    assert_eq!(back.line_text(0), "main");
}

#[test]
fn ris_resets_screen_modes_and_scrollback() {
    let theme = TerminalTheme::opencode_dark();
    let mut core = vt(10, 3);
    feed(&mut core, "\x1b[31mone\r\ntwo\r\nthree\r\nfour");
    let before = core.snapshot();
    assert_eq!(before.screen_rows[0].cells[0].fg, theme.ansi_base[1]);
    assert!(before.scrollbar.total > u64::from(before.rows));

    feed(&mut core, "\x1bc");
    let after = core.snapshot();
    assert_eq!(after.line_text(0), "");
    assert_eq!(after.screen_rows[0].cells[0].fg, theme.fg);
    assert!(!after.alt_screen);
    assert_eq!(after.scrollbar.total, u64::from(after.rows));
}

#[test]
fn scrollback_beyond_the_screen() {
    let mut core = vt(20, 3);
    for line in ["one", "two", "three", "four", "five"] {
        feed(&mut core, line);
        feed(&mut core, "\r\n");
    }
    let bottom = core.snapshot();
    assert_eq!(bottom.rows, 3);
    assert_eq!(bottom.line_text(0), "four");
    assert_eq!(bottom.line_text(1), "five");
    assert!(bottom.scrollbar.total > u64::from(bottom.rows));
    assert!(bottom.scrollbar.at_bottom);

    core.scroll(ScrollOp::Top);
    let top = core.snapshot();
    assert_eq!(top.line_text(0), "one");
    assert_eq!(top.line_text(1), "two");
    assert!(!top.scrollbar.at_bottom);

    core.scroll(ScrollOp::Bottom);
    let back = core.snapshot();
    assert_eq!(back.line_text(0), "four");
    assert!(back.scrollbar.at_bottom);
}

#[test]
fn cursor_position_and_motion() {
    let mut core = vt(20, 5);
    feed(&mut core, "\x1b[2;3H");
    let snap = core.snapshot();
    assert!(snap.cursor.in_viewport);
    assert_eq!((snap.cursor.col, snap.cursor.row), (2, 1));

    feed(&mut core, "\x1b[5C");
    let moved = core.snapshot();
    assert_eq!((moved.cursor.col, moved.cursor.row), (7, 1));

    feed(&mut core, "\x1b[3;4H");
    let placed = core.snapshot();
    assert_eq!((placed.cursor.col, placed.cursor.row), (3, 2));
}

#[test]
fn resize_reflows_and_updates_dimensions() {
    let mut core = vt(20, 4);
    feed(&mut core, "hello");
    let before = core.snapshot();
    assert_eq!((before.cols, before.rows), (20, 4));
    assert_eq!(before.line_text(0), "hello");

    core.resize(10, 8, 8, 18);
    let after = core.snapshot();
    assert_eq!((after.cols, after.rows), (10, 8));
    assert_eq!(after.line_text(0), "hello");
    assert_eq!(after.scrollbar.len, 8);
}

#[test]
fn selection_plain_text() {
    let mut core = vt(20, 3);
    feed(&mut core, "hello world");
    core.select(SelectionOp::Range {
        start: GridPoint::Viewport { col: 0, row: 0 },
        end: GridPoint::Viewport { col: 4, row: 0 },
        rectangular: false,
    });
    let snap = core.snapshot();
    assert!(snap.screen_rows[0].cells[0].selected);
    assert_eq!(core.selected_text().as_deref(), Some("hello"));
}

#[test]
fn key_encoding_alt_and_application_cursor() {
    let mut core = vt(20, 3);
    let alt_b = core.encode_key(&KeyInput {
        key: GhosttyKey::B,
        action: KeyAction::Press,
        shift: false,
        ctrl: false,
        alt: true,
        cmd: false,
        text: Some("b".to_owned()),
        unshifted_codepoint: Some('b' as u32),
    });
    assert_eq!(alt_b, b"\x1bb");

    feed(&mut core, "\x1b[?1h");
    let up = core.encode_key(&KeyInput::press(GhosttyKey::ArrowUp));
    assert_eq!(up, b"\x1bOA");
}

#[test]
fn mouse_encoding_uses_the_program_mode() {
    let mut core = vt(20, 3);
    feed(&mut core, "\x1b[?1000h\x1b[?1006h");
    let encoded = core.encode_mouse(MouseInput {
        kind: MouseKind::Press,
        button: MouseBtn::Left,
        x_px: 8.0,
        y_px: 0.0,
        shift: false,
        ctrl: false,
        alt: false,
        cmd: false,
    });
    assert!(encoded.starts_with(b"\x1b[<0;"), "got {encoded:?}");
}
