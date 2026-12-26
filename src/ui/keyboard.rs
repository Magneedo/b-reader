//! The keyboard on the screen, where there is no other. It is as wide as a
//! hand can reach, and answers as soon as a finger comes down.

use super::*;

const ROW: f32 = 54.0;
const WIDEST: f32 = 780.0;
const PAD: f32 = 6.0;

#[derive(Clone, Copy, PartialEq)]
enum Does {
    Type(char),
    Shift,
    Signs,
    Back,
    Enter,
    Hide,
}

/// What is written on the keys now.
#[derive(Default)]
pub(super) struct Keyboard {
    shift: bool,
    /// Letters, numbers, or other signs.
    signs: usize,
    /// The finger that is on it.
    finger: Option<u64>,
}

const LETTERS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const NUMBERS: [&str; 3] = ["1234567890", "@#$%&-_+()", "*\"':;!?"];
const OTHERS: [&str; 3] = ["[]{}<>^~`|", "\\=€£¥§°•…–", "“”‘’«»—"];

impl Keyboard {
    fn keys(&self, all: Rect) -> Vec<(Rect, Does)> {
        let wide = all.w / 10.0;
        let rows = [LETTERS, NUMBERS, OTHERS][self.signs];
        let mut keys = vec![];
        let mut put = |row: usize, x: f32, width: f32, does: Does| {
            let place = rect(
                all.x + x * wide,
                all.y + row as f32 * ROW,
                width * wide,
                ROW,
            );
            keys.push((place, does));
        };
        for (y, row) in rows.iter().enumerate() {
            let count = row.chars().count() as f32;
            for (i, c) in row.chars().enumerate() {
                let c = if self.shift {
                    c.to_ascii_uppercase()
                } else {
                    c
                };
                put(y, (10.0 - count) / 2.0 + i as f32, 1.0, Does::Type(c));
            }
        }
        put(2, 0.0, 1.5, Does::Shift);
        put(2, 8.5, 1.5, Does::Back);
        put(3, 0.0, 1.5, Does::Signs);
        put(3, 1.5, 1.0, Does::Hide);
        put(3, 2.5, 1.0, Does::Type('/'));
        put(3, 3.5, 3.0, Does::Type(' '));
        put(3, 6.5, 1.0, Does::Type(','));
        put(3, 7.5, 1.0, Does::Type('.'));
        put(3, 8.5, 1.5, Does::Enter);
        keys
    }
}

impl Ui {
    fn keyboard_place(&self) -> Rect {
        let width = self.width.min(WIDEST) - 2.0 * PAD;
        let top = self.height - self.keyboard + PAD;
        rect((self.width - width) / 2.0, top, width, 4.0 * ROW)
    }

    /// Answers to fingers on the keyboard, which the rest does not get.
    pub(super) fn keyboard_event(&mut self, event: &Event) -> Option<bool> {
        match *event {
            Event::Down(finger, at) if at.1 >= self.height - self.keyboard => {
                self.board.finger = Some(finger);
                let keys = self.board.keys(self.keyboard_place());
                // Beside the keys is no way through to what lies behind.
                let Some((_, does)) = keys.iter().find(|k| k.0.has(at)) else {
                    return Some(false);
                };
                match *does {
                    Does::Type(c) => {
                        self.commit = Some(c.to_string());
                        self.board.shift = false;
                    }
                    Does::Shift if self.board.signs > 0 => {
                        self.board.signs = 3 - self.board.signs;
                    }
                    Does::Shift => self.board.shift ^= true,
                    Does::Signs => {
                        self.board.signs = (self.board.signs == 0) as usize;
                        self.board.shift = false;
                    }
                    Does::Back => self.key = Some((Key::Backspace, String::new())),
                    Does::Enter => self.key = Some((Key::Enter, String::new())),
                    Does::Hide => self.unfocus(),
                }
                Some(true)
            }
            Event::Move(finger, _) if self.board.finger == Some(finger) => Some(false),
            Event::Up(finger) if self.board.finger == Some(finger) => {
                self.board.finger = None;
                Some(false)
            }
            _ => None,
        }
    }

    /// Comes and goes with a field that is written to.
    pub(super) fn keyboard_pass(&mut self) {
        let height = if self.typing() {
            4.0 * ROW + 2.0 * PAD
        } else {
            0.0
        };
        if height != self.keyboard {
            self.keyboard = height;
            self.board = Keyboard::default();
            // The field may have been under it.
            (self.reveal, self.again) = (true, true);
        }
        if height == 0.0 {
            return;
        }
        self.clip = self.window();
        let all = rect(0.0, self.height - height, self.width, height);
        self.fill(all, 0.0, BACK);
        self.fill(rect(0.0, all.y, all.w, BORDER), 0.0, LINE);
        for (r, does) in self.board.keys(self.keyboard_place()) {
            let place = r.inset(3.0, 3.0);
            let on = does == Does::Shift && self.board.shift;
            if on || !matches!(does, Does::Type(_)) {
                self.fill(place, 8.0, if on { ACCENT } else { HOVER });
            }
            self.border(place, 8.0, LINE, 1.0);
            let label = match does {
                Does::Type(' ') => continue,
                Does::Type(c) => c.to_string(),
                Does::Signs if self.board.signs > 0 => "abc".into(),
                Does::Signs => "123".into(),
                Does::Shift if self.board.signs > 0 => "#+=".into(),
                Does::Shift => {
                    self.icon(place, icons::ARROW_UPWARD, 22.0, TEXT);
                    continue;
                }
                Does::Back => {
                    self.icon(place, icons::ARROW_BACK, 22.0, TEXT);
                    continue;
                }
                Does::Enter => {
                    self.icon(place, icons::DONE, 22.0, TEXT);
                    continue;
                }
                Does::Hide => {
                    self.icon(place, icons::EXPAND_MORE, 22.0, TEXT);
                    continue;
                }
            };
            let size = if matches!(does, Does::Type(_)) {
                21.0
            } else {
                15.0
            };
            self.label_at(place, &label, Style::new(size), TEXT, Align::Center);
        }
    }
}
