//! The terminal screen kept for checkpoints: `vt100` behind the bounded parsing and safe replay boundaries the
//! Python Core built on pyte. Raw output bytes are never changed; only what the screen parses is bounded.

use std::panic::{AssertUnwindSafe, catch_unwind};

pub const MAX_CONTROL_CHARS: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ground,
    Escape,
    /// One more character belongs to the sequence (`ESC (`, `ESC #`, `ESC %`).
    One,
    Csi,
    Osc,
    /// `ESC` inside an OSC string.
    OscEscape,
}

pub struct Screen {
    parser: vt100::Parser,
    state: State,
    /// Characters of the current control sequence, not yet given to the emulator.
    sequence: String,
    count: usize,
    dropping: bool,
    osc: bool,
    escaped: bool,
    /// An unfinished UTF-8 character.
    partial: Vec<u8>,
}

impl Screen {
    pub fn new(columns: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows, columns, 0),
            state: State::Ground,
            sequence: String::new(),
            count: 0,
            dropping: false,
            osc: false,
            escaped: false,
            partial: Vec::new(),
        }
    }

    /// Whether replay may start after the bytes fed so far: no open sequence or character.
    pub fn at_boundary(&self) -> bool {
        self.state == State::Ground && !self.dropping && self.partial.is_empty()
    }

    pub fn feed(&mut self, data: &[u8]) {
        let mut bytes = std::mem::take(&mut self.partial);
        bytes.extend_from_slice(data);
        let mut out = String::new();
        let mut rest = bytes.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    text.chars().for_each(|c| self.take(c, &mut out));
                    break;
                }
                Err(error) => {
                    let (good, bad) = rest.split_at(error.valid_up_to());
                    String::from_utf8_lossy(good).chars().for_each(|c| self.take(c, &mut out));
                    match error.error_len() {
                        Some(length) => {
                            self.take('\u{fffd}', &mut out);
                            rest = &bad[length..];
                        }
                        None => {
                            self.partial = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        self.process(&out);
    }

    fn process(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let parser = &mut self.parser;
        // The emulator must never take the terminal down: start a fresh screen if it panics.
        if catch_unwind(AssertUnwindSafe(|| parser.process(text.as_bytes()))).is_err() {
            let (rows, cols) = self.parser.screen().size();
            self.parser = vt100::Parser::new(rows, cols, 0);
        }
    }

    fn take(&mut self, c: char, out: &mut String) {
        if self.dropping {
            let ended = if self.osc {
                c == '\x07' || c == '\u{9c}' || (self.escaped && c == '\\')
            } else {
                ('@'..='~').contains(&c) || c == '\x18' || c == '\x1a'
            };
            self.escaped = c == '\x1b';
            if ended {
                self.dropping = false;
                self.state = State::Ground;
            }
            return;
        }
        if self.state == State::Ground {
            match c {
                '\x1b' => self.state = State::Escape,
                '\u{9b}' => self.state = State::Csi,
                '\u{9d}' => self.state = State::Osc,
                _ => {
                    out.push(c);
                    return;
                }
            }
            self.count = 1;
            self.osc = c == '\u{9d}';
            self.sequence.clear();
            self.sequence.push(c);
            return;
        }
        self.sequence.push(c);
        self.count += 1;
        self.state = match (self.state, c) {
            (_, '\x18' | '\x1a') => State::Ground,
            (State::Escape, '[') => State::Csi,
            (State::Escape, ']') => {
                self.osc = true;
                State::Osc
            }
            (State::Escape, '(' | ')' | '#' | '%') => State::One,
            (State::Escape, _) | (State::One, _) => State::Ground,
            (State::Csi, '@'..='~') => State::Ground,
            (State::Csi, _) => State::Csi,
            (State::Osc, '\x07' | '\u{9c}') => State::Ground,
            (State::Osc, '\x1b') => State::OscEscape,
            (State::Osc, _) => State::Osc,
            (State::OscEscape, '\\') => State::Ground,
            (State::OscEscape, _) => State::Osc,
            (State::Ground, _) => State::Ground,
        };
        if self.state == State::Ground {
            self.finish_sequence(out);
        } else if self.count >= MAX_CONTROL_CHARS {
            self.dropping = true;
            self.escaped = c == '\x1b';
            self.sequence.clear();
        }
    }

    fn finish_sequence(&mut self, out: &mut String) {
        let sequence = std::mem::take(&mut self.sequence);
        let body = sequence.strip_prefix("\x1b[").or_else(|| sequence.strip_prefix('\u{9b}'));
        let alternate = body.and_then(|b| b.strip_prefix('?')).and_then(|b| {
            let enter = match b.chars().last()? {
                'h' => true,
                'l' => false,
                _ => return None,
            };
            let modes: Vec<&str> = b[..b.len() - 1].split(';').collect();
            let other: Vec<&str> = modes.iter().copied().filter(|m| !matches!(*m, "47" | "1047" | "1049")).collect();
            (other.len() != modes.len()).then(|| (enter, other.join(";")))
        });
        let Some((enter, other)) = alternate else {
            out.push_str(&sequence);
            return;
        };
        // All three alternate-screen modes behave as 1049: a cleared screen, the cursor restored on the way out.
        self.process(out);
        out.clear();
        if enter != self.parser.screen().alternate_screen() {
            self.process(if enter { "\x1b[?1049h\x1b[H" } else { "\x1b[?1049l" });
        }
        if !other.is_empty() {
            out.push_str(&format!("\x1b[?{other}{}", if enter { 'h' } else { 'l' }));
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (old, width) = self.parser.screen().size();
        if rows < old {
            // Shrinking takes blank lines from the bottom first, then lines from the top, keeping the cursor's place.
            let screen = self.parser.screen();
            let filled = |row: u16| (0..width).any(|col| screen.cell(row, col).is_some_and(vt100::Cell::has_contents));
            let used =
                (0..old).rev().find(|&row| filled(row)).map_or(0, |row| row + 1).max(screen.cursor_position().0 + 1);
            let drop = used.saturating_sub(rows).min(old - rows);
            if drop > 0 {
                self.process(&format!("\x1b7\x1b[r\x1b[H\x1b[{drop}M\x1b8"));
            }
        }
        let parser = &mut self.parser;
        if catch_unwind(AssertUnwindSafe(|| parser.set_size(rows, cols))).is_err() {
            self.parser = vt100::Parser::new(rows, cols, 0);
        }
    }

    pub fn display(&self) -> Vec<String> {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        (0..rows)
            .map(|row| {
                (0..cols)
                    .filter_map(|col| screen.cell(row, col))
                    .filter(|cell| !cell.is_wide_continuation())
                    .map(|cell| if cell.has_contents() { cell.contents() } else { " ".into() })
                    .collect()
            })
            .collect()
    }

    /// `(x, y)`.
    pub fn cursor(&self) -> (u16, u16) {
        let (row, col) = self.parser.screen().cursor_position();
        (col, row)
    }

    pub fn alternate(&self) -> bool {
        self.parser.screen().alternate_screen()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_utf8_alternate_screen_and_bounds() {
        let mut screen = Screen::new(20, 4);
        screen.feed(b"main \xe2");
        assert!(!screen.at_boundary());
        screen.feed(b"\x82\xac\x1b[?");
        assert!(!screen.at_boundary());
        screen.feed(b"1047h");
        assert!(screen.at_boundary() && screen.alternate());
        screen.feed(b"other");
        assert_eq!(screen.display()[0].trim_end(), "other");
        screen.feed(b"\x1b[?47l");
        assert_eq!(screen.display()[0].trim_end(), "main \u{20ac}");
        assert_eq!(screen.cursor(), (6, 0));
        for (prefix, end) in [("\x1b]0;", "\x07"), ("\x1b[", "m")] {
            screen.feed(prefix.as_bytes());
            screen.feed("1".repeat(MAX_CONTROL_CHARS * 2).as_bytes());
            assert!(!screen.at_boundary());
            screen.feed(end.as_bytes());
            assert!(screen.at_boundary());
        }
        screen.feed(b"ok");
        assert_eq!(screen.display()[0].trim_end(), "main \u{20ac}ok");
        screen.feed(b"\r\n\r\n\r\nlast");
        screen.resize(2, 10);
        assert_eq!(screen.display(), ["          ", "last      "]);
    }

    /// The expected rows and cursors are what the Python screen (pyte) shows for the same bytes and resize.
    #[test]
    fn wide_characters_alternate_screen_and_resize_match_python() {
        type Case<'a> = (u16, u16, &'a str, Option<(u16, u16)>, &'a [&'a str], (u16, u16));
        let cases: &[Case<'_>] = &[
            (
                4,
                12,
                "中文ab\r\n\x1b[?1049h\x1b[Halt 🎉\x1b[?1049l$ ",
                None,
                &["中文ab      ", "$           ", "            ", "            "],
                (2, 1),
            ),
            // pyte deletes the top line of a cleared screen even with blank lines below it; this keeps it.
            (4, 12, "keep\r\n\x1b[?1049h\x1b[Halt 🎉", Some((3, 8)), &["alt 🎉  ", "        ", "        "], (6, 0)),
            // Unlike pyte, a wide character that does not fit wraps whole, as real terminals do.
            (3, 10, "123456789中x", None, &["123456789 ", "中x       ", "          "], (3, 1)),
            (3, 10, "abc中文de\r\nxy", Some((3, 4)), &["abc中", "xy  ", "    "], (2, 1)),
            (4, 10, "1\r\n2\r\n3\r\n4\r\n5\r\n6", Some((3, 10)), &["4         ", "5         ", "6         "], (1, 2)),
            (
                4,
                10,
                "1\r\n2\r\n3\r\n4\r\n5\r\n6",
                Some((6, 10)),
                &["3         ", "4         ", "5         ", "6         ", "          ", "          "],
                (1, 3),
            ),
            (4, 10, "1\r\n2", Some((2, 10)), &["1         ", "2         "], (1, 1)),
            (
                3,
                10,
                "hello\x1b[3D\x1b[K\x1b[2;3Hzz\x1b[1;1H\x1b[1P",
                None,
                &["e         ", "  zz      ", "          "],
                (0, 0),
            ),
            (
                3,
                10,
                "a\tb\x1b[31mred\x1b[0m\x1b]0;title\x07!",
                None,
                &["a       br", "ed!       ", "          "],
                (3, 1),
            ),
        ];
        for (rows, cols, input, size, display, cursor) in cases {
            let mut screen = Screen::new(*cols, *rows);
            // One byte at a time: sequences and characters arrive split.
            input.as_bytes().chunks(1).for_each(|byte| screen.feed(byte));
            if let Some((rows, cols)) = size {
                screen.resize(*rows, *cols);
            }
            assert_eq!(
                (screen.display(), screen.cursor()),
                (display.iter().map(|s| s.to_string()).collect(), *cursor),
                "{input:?}"
            );
        }
    }
}
