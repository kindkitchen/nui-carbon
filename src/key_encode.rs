use crate::decoration::{KeyBase, KeyChord, KeyMods};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireKeyKind {
    Press,
    Repeat,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireKeyEvent {
    pub chord: KeyChord,
    pub base_layout_chord: Option<KeyChord>,
    pub kind: WireKeyKind,
}

impl WireKeyEvent {
    pub fn from_crossterm(ev: KeyEvent) -> Option<Self> {
        let kind = match ev.kind {
            KeyEventKind::Press => WireKeyKind::Press,
            KeyEventKind::Repeat => WireKeyKind::Repeat,
            KeyEventKind::Release => WireKeyKind::Release,
        };
        let mut mods = KeyMods {
            ctrl: ev.modifiers.contains(KeyModifiers::CONTROL),
            alt: ev.modifiers.contains(KeyModifiers::ALT),
            super_key: ev.modifiers.contains(KeyModifiers::SUPER)
                || ev.modifiers.contains(KeyModifiers::META),
            shift: ev.modifiers.contains(KeyModifiers::SHIFT),
        };

        let key = match ev.code {
            KeyCode::Backspace => KeyBase::Backspace,
            KeyCode::Enter => KeyBase::Enter,
            KeyCode::Left => KeyBase::Left,
            KeyCode::Right => KeyBase::Right,
            KeyCode::Up => KeyBase::Up,
            KeyCode::Down => KeyBase::Down,
            KeyCode::Home => KeyBase::Home,
            KeyCode::End => KeyBase::End,
            KeyCode::PageUp => KeyBase::PageUp,
            KeyCode::PageDown => KeyBase::PageDown,
            KeyCode::Tab => {
                if mods.shift {
                    mods.shift = false;
                    KeyBase::BackTab
                } else {
                    KeyBase::Tab
                }
            }
            KeyCode::BackTab => {
                mods.shift = false;
                KeyBase::BackTab
            }
            KeyCode::Delete => KeyBase::Delete,
            KeyCode::Insert => KeyBase::Insert,
            KeyCode::F(n) => KeyBase::F(n),
            KeyCode::Esc => KeyBase::Esc,
            KeyCode::Char(' ') => KeyBase::Space,
            KeyCode::Char(c) => {
                let chord = KeyChord::from_char_with_mods(mods, c);
                let base_layout_chord =
                    non_latin_base_qwerty_char(c).map(|latin| KeyChord::from_char_with_mods(mods, latin));
                return Some(Self {
                    chord,
                    base_layout_chord,
                    kind,
                });
            }
            _ => return None,
        };

        Some(Self {
            chord: KeyChord { mods, key },
            base_layout_chord: None,
            kind,
        })
    }

    /// Layout-independent chord check: when `Ctrl`, `Alt`, or `Super` is pressed,
    /// matches either the primary chord or the physical base-layout Latin key.
    pub fn candidate_chords(&self) -> [Option<&KeyChord>; 2] {
        if self.chord.mods.any_chord_mod() {
            [Some(&self.chord), self.base_layout_chord.as_ref()]
        } else {
            [Some(&self.chord), None]
        }
    }
}

/// Maps common non-Latin physical key characters (e.g. Cyrillic JCUKEN, Greek, Hebrew)
/// to their base US-QWERTY physical key so modified chords (`Ctrl`/`Alt`/`Super`) keep working
/// even on outer terminals that report localized codepoints instead of Kitty base-layout keys.
pub fn non_latin_base_qwerty_char(ch: char) -> Option<char> {
    let lower = ch.to_lowercase().next().unwrap_or(ch);
    let mapped = match lower {
        // Cyrillic (Russian / Ukrainian JCUKEN -> US QWERTY)
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' | 'ї' => ']',
        'ф' => 'a',
        'ы' | 'і' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'ж' => ';',
        'э' | 'є' => '\'',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        'ё' | 'ґ' => '`',
        // Greek -> QWERTY
        'ς' => 'w',
        'ε' => 'e',
        'ρ' => 'r',
        'τ' => 't',
        'υ' => 'y',
        'θ' => 'u',
        'ι' => 'i',
        'ο' => 'o',
        'π' => 'p',
        'α' => 'a',
        'σ' => 's',
        'δ' => 'd',
        'φ' => 'f',
        'γ' => 'g',
        'η' => 'h',
        'ξ' => 'j',
        'κ' => 'k',
        'λ' => 'l',
        'ζ' => 'z',
        'χ' => 'x',
        'ψ' => 'c',
        'ω' => 'v',
        'β' => 'b',
        'ν' => 'n',
        'μ' => 'm',
        // Hebrew -> QWERTY
        '/' => '/',
        'ק' => 'e',
        'ר' => 'r',
        'א' => 't',
        'ט' => 'y',
        'ו' => 'u',
        'ן' => 'i',
        'ם' => 'o',
        'פ' => 'p',
        'ש' => 'a',
        'ד' => 's',
        'ג' => 'd',
        'כ' => 'f',
        'ע' => 'g',
        'י' => 'h',
        'ח' => 'j',
        'ל' => 'k',
        'ך' => 'l',
        'ז' => 'z',
        'ס' => 'x',
        'ב' => 'c',
        'ה' => 'v',
        'נ' => 'b',
        'מ' => 'n',
        'צ' => 'm',
        'ת' => ',',
        _ => return None,
    };
    Some(mapped)
}

fn xterm_modifier_param(mods: KeyMods) -> u8 {
    let mut m = 1u8;
    if mods.shift {
        m += 1;
    }
    if mods.alt {
        m += 2;
    }
    if mods.ctrl {
        m += 4;
    }
    if mods.super_key {
        m += 8;
    }
    m
}

/// Encodes a key event into raw bytes for an inner PTY according to the inner program's
/// active screen Kitty keyboard flags or xterm `modifyOtherKeys` level.
pub fn encode_key_for_pty(ev: &WireKeyEvent, kitty_flags: u16, modify_other_keys: u8) -> Vec<u8> {
    let report_events = (kitty_flags & 0b0010) != 0;
    if ev.kind == WireKeyKind::Release && !report_events {
        return Vec::new();
    }

    if kitty_flags != 0 {
        if let Some(seq) = encode_kitty_csi_u(ev, report_events) {
            return seq;
        }
    }

    let mods = ev.chord.mods;
    let mod_param = xterm_modifier_param(mods);

    if modify_other_keys >= 2 && mod_param > 1 {
        if let Some(cp) = key_codepoint(&ev.chord.key, mods.shift) {
            return format!("\x1b[27;{mod_param};{cp}~").into_bytes();
        }
    }

    encode_legacy_vt(&ev.chord)
}

fn key_codepoint(key: &KeyBase, shift: bool) -> Option<u32> {
    match *key {
        KeyBase::Char(c) => {
            let out = if shift && c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c
            };
            Some(out as u32)
        }
        KeyBase::Space => Some(b' ' as u32),
        KeyBase::Enter => Some(13),
        KeyBase::Tab => Some(9),
        KeyBase::BackTab => Some(9),
        KeyBase::Backspace => Some(127),
        KeyBase::Esc => Some(27),
        _ => None,
    }
}

fn encode_kitty_csi_u(ev: &WireKeyEvent, report_events: bool) -> Option<Vec<u8>> {
    let mut mods = ev.chord.mods;
    if ev.chord.key == KeyBase::BackTab {
        mods.shift = true;
    }
    let mod_param = xterm_modifier_param(mods);
    let event_suffix = if report_events {
        match ev.kind {
            WireKeyKind::Press => "",
            WireKeyKind::Repeat => ":2",
            WireKeyKind::Release => ":3",
        }
    } else {
        ""
    };

    if let Some(cp) = key_codepoint(&ev.chord.key, false) {
        if mod_param == 1 && event_suffix.is_empty() {
            return Some(format!("\x1b[{cp}u").into_bytes());
        }
        return Some(format!("\x1b[{cp};{mod_param}{event_suffix}u").into_bytes());
    }

    let (num, suffix) = match ev.chord.key {
        KeyBase::Up => (1, 'A'),
        KeyBase::Down => (1, 'B'),
        KeyBase::Right => (1, 'C'),
        KeyBase::Left => (1, 'D'),
        KeyBase::Home => (1, 'H'),
        KeyBase::End => (1, 'F'),
        KeyBase::Insert => (2, '~'),
        KeyBase::Delete => (3, '~'),
        KeyBase::PageUp => (5, '~'),
        KeyBase::PageDown => (6, '~'),
        KeyBase::F(1) => (1, 'P'),
        KeyBase::F(2) => (1, 'Q'),
        KeyBase::F(3) => (1, 'R'),
        KeyBase::F(4) => (1, 'S'),
        KeyBase::F(5) => (15, '~'),
        KeyBase::F(6) => (17, '~'),
        KeyBase::F(7) => (18, '~'),
        KeyBase::F(8) => (19, '~'),
        KeyBase::F(9) => (20, '~'),
        KeyBase::F(10) => (21, '~'),
        KeyBase::F(11) => (23, '~'),
        KeyBase::F(12) => (24, '~'),
        _ => return None,
    };

    if mod_param == 1 && event_suffix.is_empty() {
        if num == 1 {
            Some(format!("\x1b[{suffix}").into_bytes())
        } else {
            Some(format!("\x1b[{num}{suffix}").into_bytes())
        }
    } else {
        Some(format!("\x1b[{num};{mod_param}{event_suffix}{suffix}").into_bytes())
    }
}

fn encode_legacy_vt(chord: &KeyChord) -> Vec<u8> {
    let mods = chord.mods;
    let mod_param = xterm_modifier_param(mods);

    match chord.key {
        KeyBase::Char(c) => {
            let mut out = Vec::new();
            if mods.alt {
                out.push(0x1b);
            }
            if mods.ctrl {
                let lc = c.to_ascii_lowercase();
                if lc.is_ascii_lowercase() {
                    out.push((lc as u8) - b'a' + 1);
                    return out;
                }
                match c {
                    '@' | '`' => {
                        out.push(0);
                        return out;
                    }
                    '[' => {
                        out.push(0x1b);
                        return out;
                    }
                    '\\' => {
                        out.push(0x1c);
                        return out;
                    }
                    ']' => {
                        out.push(0x1d);
                        return out;
                    }
                    '^' => {
                        out.push(0x1e);
                        return out;
                    }
                    '_' | '/' => {
                        out.push(0x1f);
                        return out;
                    }
                    '?' => {
                        out.push(0x7f);
                        return out;
                    }
                    _ => {}
                }
            }
            let actual = if mods.shift && c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c
            };
            let mut buf = [0u8; 4];
            out.extend_from_slice(actual.encode_utf8(&mut buf).as_bytes());
            out
        }
        KeyBase::Space => {
            if mods.ctrl {
                if mods.alt {
                    vec![0x1b, 0x00]
                } else {
                    vec![0x00]
                }
            } else if mods.alt {
                vec![0x1b, b' ']
            } else {
                vec![b' ']
            }
        }
        KeyBase::Enter => {
            if mods.alt {
                vec![0x1b, b'\r']
            } else {
                vec![b'\r']
            }
        }
        KeyBase::Backspace => {
            let byte = if mods.ctrl { 0x08 } else { 0x7f };
            if mods.alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            }
        }
        KeyBase::Esc => {
            if mods.alt {
                vec![0x1b, 0x1b]
            } else {
                vec![0x1b]
            }
        }
        KeyBase::Tab => vec![b'\t'],
        KeyBase::BackTab => b"\x1b[Z".to_vec(),
        KeyBase::Up => modified_cursor_seq('A', mod_param),
        KeyBase::Down => modified_cursor_seq('B', mod_param),
        KeyBase::Right => modified_cursor_seq('C', mod_param),
        KeyBase::Left => modified_cursor_seq('D', mod_param),
        KeyBase::Home => modified_cursor_seq('H', mod_param),
        KeyBase::End => modified_cursor_seq('F', mod_param),
        KeyBase::Insert => modified_tilde_seq(2, mod_param),
        KeyBase::Delete => modified_tilde_seq(3, mod_param),
        KeyBase::PageUp => modified_tilde_seq(5, mod_param),
        KeyBase::PageDown => modified_tilde_seq(6, mod_param),
        KeyBase::F(n) => match n {
            1 => modified_ss3_or_csi('P', mod_param),
            2 => modified_ss3_or_csi('Q', mod_param),
            3 => modified_ss3_or_csi('R', mod_param),
            4 => modified_ss3_or_csi('S', mod_param),
            5 => modified_tilde_seq(15, mod_param),
            6 => modified_tilde_seq(17, mod_param),
            7 => modified_tilde_seq(18, mod_param),
            8 => modified_tilde_seq(19, mod_param),
            9 => modified_tilde_seq(20, mod_param),
            10 => modified_tilde_seq(21, mod_param),
            11 => modified_tilde_seq(23, mod_param),
            12 => modified_tilde_seq(24, mod_param),
            _ => Vec::new(),
        },
    }
}

fn modified_cursor_seq(final_ch: char, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        format!("\x1b[{final_ch}").into_bytes()
    } else {
        format!("\x1b[1;{mod_param}{final_ch}").into_bytes()
    }
}

fn modified_ss3_or_csi(final_ch: char, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        format!("\x1bO{final_ch}").into_bytes()
    } else {
        format!("\x1b[1;{mod_param}{final_ch}").into_bytes()
    }
}

fn modified_tilde_seq(num: u8, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        format!("\x1b[{num}~").into_bytes()
    } else {
        format!("\x1b[{num};{mod_param}~").into_bytes()
    }
}

pub fn encode_paste_for_pty(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let sanitized = text.replace("\x1b[201~", "");
        let mut out = Vec::with_capacity(sanitized.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
}
