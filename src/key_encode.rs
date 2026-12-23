use crate::decoration::{KeyBase, KeyChord, KeyMods};
use crate::ipc::{ClientEvent, WireMouseButton, WireMouseEvent, WireMouseKind};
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
                return Some(Self::from_char_and_mods(c, mods, None, kind));
            }
            _ => return None,
        };

        let base_layout_chord = legacy_special_base_alias(&key, mods);
        Some(Self {
            chord: KeyChord { mods, key },
            base_layout_chord,
            kind,
        })
    }

    pub fn from_char_and_mods(
        c: char,
        mods: KeyMods,
        explicit_base: Option<char>,
        kind: WireKeyKind,
    ) -> Self {
        let chord = KeyChord::from_char_with_mods(mods, c);
        let base_layout_chord = if let Some(b) = explicit_base {
            Some(KeyChord::from_char_with_mods(mods, b))
        } else if let Some((opt_latin, opt_shifted)) = macos_option_char_to_qwerty(c) {
            let mut alt_mods = mods;
            alt_mods.alt = true;
            if opt_shifted {
                alt_mods.shift = true;
            }
            Some(KeyChord::from_char_with_mods(alt_mods, opt_latin))
        } else {
            non_latin_base_qwerty_char(c).map(|latin| KeyChord::from_char_with_mods(mods, latin))
        };
        Self {
            chord,
            base_layout_chord,
            kind,
        }
    }

    /// Layout-independent chord check: matches primary chord OR physical base-layout / macOS Option chord.
    pub fn candidate_chords(&self) -> [Option<&KeyChord>; 2] {
        if self.chord.mods.any_chord_mod()
            || self
                .base_layout_chord
                .as_ref()
                .is_some_and(|b| b.mods.any_chord_mod())
        {
            [Some(&self.chord), self.base_layout_chord.as_ref()]
        } else {
            [Some(&self.chord), None]
        }
    }
}

/// Legacy VT terminals collapse `Ctrl+I` -> `Tab`, `Ctrl+M` -> `Enter`, and `Ctrl+Backspace` -> `Backspace`.
/// When `Alt` is combined with them (`\x1b\t`, `\x1b\x7f`, `\x1b\r`), expose the `Ctrl+Alt+...` equivalent
/// as `base_layout_chord` so `Ctrl+Alt+I`, `Ctrl+Alt+Backspace`, and `Ctrl+Alt+Enter` work even without Kitty protocol!
fn legacy_special_base_alias(key: &KeyBase, mods: KeyMods) -> Option<KeyChord> {
    if mods.alt && !mods.ctrl && !mods.super_key && !mods.shift {
        let ctrl_alt = KeyMods {
            ctrl: true,
            alt: true,
            super_key: false,
            shift: false,
        };
        return match key {
            KeyBase::Tab => Some(KeyChord {
                mods: ctrl_alt,
                key: KeyBase::Char('i'),
            }),
            KeyBase::Backspace => Some(KeyChord {
                mods: ctrl_alt,
                key: KeyBase::Backspace,
            }),
            KeyBase::Enter => Some(KeyChord {
                mods: ctrl_alt,
                key: KeyBase::Enter,
            }),
            _ => None,
        };
    }
    None
}

/// Maps macOS US Option-key Unicode symbols back to `(latin_char, shifted)` so `Ctrl+Option+<key>`
/// works even if "Use Option as Meta/Alt" is disabled in the user's macOS terminal emulator.
pub fn macos_option_char_to_qwerty(ch: char) -> Option<(char, bool)> {
    let pair = match ch {
        'å' => ('a', false),
        '∫' => ('b', false),
        'ç' => ('c', false),
        '∂' => ('d', false),
        '´' => ('e', false),
        'ƒ' => ('f', false),
        '©' => ('g', false),
        '˙' => ('h', false),
        'ˆ' => ('i', false),
        '∆' => ('j', false),
        '˚' => ('k', false),
        '¬' => ('l', false),
        'µ' => ('m', false),
        '˜' => ('n', false),
        'ø' => ('o', false),
        'π' => ('p', false),
        'œ' => ('q', false),
        '®' => ('r', false),
        'ß' => ('s', false),
        '†' => ('t', false),
        '¨' => ('u', false),
        '√' => ('v', false),
        '∑' => ('w', false),
        '≈' => ('x', false),
        '¥' => ('y', false),
        'Ω' => ('z', false),
        '≤' => (',', false),
        '≥' => ('.', false),
        '÷' => ('/', false),
        '«' => ('\\', false),
        '◊' => ('v', true),
        _ => return None,
    };
    Some(pair)
}

/// Maps common non-Latin physical key characters (Cyrillic JCUKEN, Greek, Hebrew)
/// to their base US-QWERTY physical key.
pub fn non_latin_base_qwerty_char(ch: char) -> Option<char> {
    let lower = ch.to_lowercase().next().unwrap_or(ch);
    let mapped = match lower {
        // Cyrillic -> US QWERTY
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

// ---------- Direct Streaming Outer-TTY Input Parser (`poll(2)` compatible, OSC/CSI safe) ----------

#[derive(Debug, Default)]
pub struct TtyInputParser {
    buf: Vec<u8>,
    in_paste: bool,
    paste_accum: Vec<u8>,
    pub kitty_supported: bool,
    pub da1_received: bool,
}

impl TtyInputParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_pending_esc(&self) -> bool {
        !self.in_paste && (self.buf == [0x1b] || self.buf == [0x1b, 0x1b])
    }

    /// Flushes a lone `\x1b` (or `\x1b\x1b`) after the short Escape disambiguation timeout elapses.
    pub fn flush_pending_esc(&mut self) -> Vec<ClientEvent> {
        let mut out = Vec::new();
        if !self.in_paste {
            if self.buf == [0x1b] {
                self.buf.clear();
                out.push(ClientEvent::Key(WireKeyEvent {
                    chord: KeyChord {
                        mods: KeyMods::NONE,
                        key: KeyBase::Esc,
                    },
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                }));
            } else if self.buf == [0x1b, 0x1b] {
                self.buf.clear();
                out.push(ClientEvent::Key(WireKeyEvent {
                    chord: KeyChord {
                        mods: KeyMods {
                            alt: true,
                            ..KeyMods::NONE
                        },
                        key: KeyBase::Esc,
                    },
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                }));
            }
        }
        out
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<ClientEvent> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();

        loop {
            if self.in_paste {
                if let Some(end_pos) = find_subslice(&self.buf, b"\x1b[201~") {
                    self.paste_accum.extend_from_slice(&self.buf[..end_pos]);
                    self.buf.drain(..end_pos + 6);
                    self.in_paste = false;
                    let text = String::from_utf8_lossy(&self.paste_accum).into_owned();
                    self.paste_accum.clear();
                    events.push(ClientEvent::Paste(text));
                    continue;
                } else {
                    // Keep up to 5 trailing bytes in `self.buf` in case `\x1b[201~` is split across reads.
                    if self.buf.len() > 6 {
                        let take = self.buf.len() - 6;
                        self.paste_accum.extend_from_slice(&self.buf[..take]);
                        self.buf.drain(..take);
                    }
                    break;
                }
            }

            if self.buf.is_empty() {
                break;
            }

            if self.buf[0] == 0x1b {
                if self.buf.len() == 1 {
                    // Wait briefly for possible escape sequence continuation.
                    break;
                }
                match self.buf[1] {
                    b'[' => {
                        // CSI sequence: `\x1b[ ... <0x40..=0x7e>`
                        if let Some(fin_idx) = self.buf[2..]
                            .iter()
                            .position(|&b| (0x40..=0x7e).contains(&b))
                            .map(|p| p + 2)
                        {
                            let seq: Vec<u8> = self.buf.drain(..=fin_idx).collect();
                            self.decode_csi(&seq[2..], &mut events);
                            continue;
                        } else if self.buf.len() > 256 {
                            self.buf.drain(..2);
                            continue;
                        } else {
                            break;
                        }
                    }
                    b']' => {
                        // OSC response (`\x1b] ... \x07` or `\x1b] ... \x1b\\`) — NEVER leak as keystrokes!
                        if let Some((payload_end, drain_len)) = find_osc_terminator(&self.buf[2..])
                        {
                            let osc_payload = self.buf[2..2 + payload_end].to_vec();
                            self.buf.drain(..2 + drain_len);
                            self.decode_osc(&osc_payload, &mut events);
                            continue;
                        } else if self.buf.len() > 16 * 1024 {
                            self.buf.clear();
                            break;
                        } else {
                            break;
                        }
                    }
                    b'P' | b'^' | b'_' => {
                        // DCS / PM / APC string terminated by ST (`\x1b\\`) or BEL (`\x07`) — swallow cleanly.
                        if let Some((_, drain_len)) = find_osc_terminator(&self.buf[2..]) {
                            self.buf.drain(..2 + drain_len);
                            continue;
                        } else if self.buf.len() > 16 * 1024 {
                            self.buf.clear();
                            break;
                        } else {
                            break;
                        }
                    }
                    b'O' => {
                        // SS3 sequence: `\x1bO <final>`
                        if self.buf.len() < 3 {
                            break;
                        }
                        let final_b = self.buf[2];
                        self.buf.drain(..3);
                        if let Some(kev) = decode_ss3(final_b) {
                            events.push(ClientEvent::Key(kev));
                        }
                        continue;
                    }
                    0x1b => {
                        if self.buf.len() == 2 {
                            // Could be `\x1b\x1b[A` (Alt+Arrow in some terminals) or `Alt+Esc` — wait briefly if only 2 bytes.
                            break;
                        }
                        // Consume leading `\x1b` as `Alt` modifier or emit `Alt+Esc` if not `[` / `O`.
                        if self.buf[2] == b'[' || self.buf[2] == b'O' {
                            // `\x1b\x1b[...` -> Alt + CSI/SS3! Drop first ESC and mark Alt on resulting key.
                            self.buf.remove(0);
                            continue_alt_wrap(self, &mut events);
                            continue;
                        } else {
                            self.buf.drain(..2);
                            events.push(ClientEvent::Key(WireKeyEvent {
                                chord: KeyChord {
                                    mods: KeyMods {
                                        alt: true,
                                        ..KeyMods::NONE
                                    },
                                    key: KeyBase::Esc,
                                },
                                base_layout_chord: None,
                                kind: WireKeyKind::Press,
                            }));
                            continue;
                        }
                    }
                    _ => {
                        // `ESC` + single byte or UTF-8 char = `Alt + <key>`!
                        let Some((kev, consumed)) = decode_plain_byte_or_utf8(&self.buf[1..], true)
                        else {
                            break;
                        };
                        self.buf.drain(..1 + consumed);
                        events.push(ClientEvent::Key(kev));
                        continue;
                    }
                }
            }

            let Some((kev, consumed)) = decode_plain_byte_or_utf8(&self.buf, false) else {
                break;
            };
            self.buf.drain(..consumed);
            events.push(ClientEvent::Key(kev));
        }

        events
    }

    fn decode_osc(&mut self, osc: &[u8], events: &mut Vec<ClientEvent>) {
        let Ok(s) = std::str::from_utf8(osc) else {
            return;
        };
        let Some((code, rest)) = s.split_once(';') else {
            return;
        };
        match code {
            "10" => {
                if let Some(rgb) = parse_x11_rgb(rest) {
                    events.push(ClientEvent::TerminalPalette {
                        fg_rgb: Some(rgb),
                        bg_rgb: None,
                        indexed: Vec::new(),
                        dark_mode: None,
                    });
                }
            }
            "11" => {
                if let Some((r, g, b)) = parse_x11_rgb(rest) {
                    let luma =
                        (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
                    events.push(ClientEvent::TerminalPalette {
                        fg_rgb: None,
                        bg_rgb: Some((r, g, b)),
                        indexed: Vec::new(),
                        dark_mode: Some(luma < 128),
                    });
                }
            }
            "4" => {
                if let Some((idx_s, color_s)) = rest.split_once(';') {
                    if let (Ok(idx), Some(rgb)) = (idx_s.trim().parse::<u8>(), parse_x11_rgb(color_s))
                    {
                        events.push(ClientEvent::TerminalPalette {
                            fg_rgb: None,
                            bg_rgb: None,
                            indexed: vec![(idx, rgb)],
                            dark_mode: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn decode_csi(&mut self, csi: &[u8], events: &mut Vec<ClientEvent>) {
        let Some((&final_b, params_raw)) = csi.split_last() else {
            return;
        };
        let Ok(params) = std::str::from_utf8(params_raw) else {
            return;
        };

        // 1. Capability / status responses (`CSI ? ... c`, `CSI > ... c`, `CSI ? flags u`, `CSI ? 997 ; N n`, `CSI ... R`)
        if let Some(inner) = params.strip_prefix('?') {
            if final_b == b'c' {
                self.da1_received = true;
                return;
            }
            if final_b == b'u' {
                self.kitty_supported = true;
                return;
            }
            if final_b == b'n' {
                if let Some(scheme) = inner.strip_prefix("997;") {
                    let dark = match scheme.trim() {
                        "1" => Some(true),
                        "2" => Some(false),
                        _ => None,
                    };
                    if dark.is_some() {
                        events.push(ClientEvent::TerminalPalette {
                            fg_rgb: None,
                            bg_rgb: None,
                            indexed: Vec::new(),
                            dark_mode: dark,
                        });
                    }
                }
                return;
            }
            return;
        }
        if params.starts_with('>') {
            // DA2 response (`CSI > ... c`) — swallow cleanly.
            return;
        }

        // 2. Focus events (`CSI I` / `CSI O`)
        if params.is_empty() && final_b == b'I' {
            events.push(ClientEvent::FocusGained);
            return;
        }
        if params.is_empty() && final_b == b'O' {
            events.push(ClientEvent::FocusLost);
            return;
        }

        // 3. SGR Mouse (`CSI < btn ; col ; row M` or `m`)
        if let Some(sgr) = params.strip_prefix('<') {
            if final_b == b'M' || final_b == b'm' {
                if let Some(mev) = decode_sgr_mouse(sgr, final_b == b'm') {
                    events.push(ClientEvent::Mouse(mev));
                }
            }
            return;
        }

        // 4. Bracketed paste start (`CSI 200 ~`)
        if final_b == b'~' && params == "200" {
            self.in_paste = true;
            self.paste_accum.clear();
            return;
        }

        // 5. Kitty CSI-u (`CSI key[:shifted[:base]] [; mods[:event] [; text]] u`)
        if final_b == b'u' {
            if let Some(kev) = decode_kitty_csi_u(params) {
                events.push(ClientEvent::Key(kev));
            }
            return;
        }

        // 6. xterm `modifyOtherKeys` (`CSI 27 ; mod ; code ~`)
        if final_b == b'~' && params.starts_with("27;") {
            let mut parts = params.split(';');
            let _ = parts.next();
            if let (Some(mod_s), Some(cp_s)) = (parts.next(), parts.next()) {
                let (mods, kind) = parse_mod_and_kind(mod_s);
                if let Ok(cp) = cp_s.parse::<u32>() {
                    if let Some(kev) = key_from_codepoint(cp, None, mods, kind) {
                        events.push(ClientEvent::Key(kev));
                    }
                }
            }
            return;
        }

        // 7. Standard / Kitty functional keys (`CSI [num] [; mod[:event]] <A..D|H|F|P..S|Z|~>`)
        let mut parts = params.split(';');
        let first_num = parts
            .next()
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u16>().ok());
        let (mut mods, kind) = parts
            .next()
            .map(parse_mod_and_kind)
            .unwrap_or((KeyMods::NONE, WireKeyKind::Press));

        let key = match final_b {
            b'A' => KeyBase::Up,
            b'B' => KeyBase::Down,
            b'C' => KeyBase::Right,
            b'D' => KeyBase::Left,
            b'H' => KeyBase::Home,
            b'F' => KeyBase::End,
            b'P' => KeyBase::F(1),
            b'Q' => KeyBase::F(2),
            b'R' => KeyBase::F(3),
            b'S' => KeyBase::F(4),
            b'Z' => {
                mods.shift = false;
                KeyBase::BackTab
            }
            b'~' => match first_num.unwrap_or(0) {
                1 | 7 => KeyBase::Home,
                2 => KeyBase::Insert,
                3 => KeyBase::Delete,
                4 | 8 => KeyBase::End,
                5 => KeyBase::PageUp,
                6 => KeyBase::PageDown,
                11 => KeyBase::F(1),
                12 => KeyBase::F(2),
                13 => KeyBase::F(3),
                14 => KeyBase::F(4),
                15 => KeyBase::F(5),
                17 => KeyBase::F(6),
                18 => KeyBase::F(7),
                19 => KeyBase::F(8),
                20 => KeyBase::F(9),
                21 => KeyBase::F(10),
                23 => KeyBase::F(11),
                24 => KeyBase::F(12),
                _ => return,
            },
            _ => return,
        };

        let base_layout_chord = legacy_special_base_alias(&key, mods);
        events.push(ClientEvent::Key(WireKeyEvent {
            chord: KeyChord { mods, key },
            base_layout_chord,
            kind,
        }));
    }
}

fn continue_alt_wrap(parser: &mut TtyInputParser, events: &mut Vec<ClientEvent>) {
    let taken = std::mem::take(&mut parser.buf);
    let mut sub = parser.feed_bytes(&taken);
    for ev in &mut sub {
        if let ClientEvent::Key(ref mut k) = ev {
            k.chord.mods.alt = true;
            if let Some(ref mut b) = k.base_layout_chord {
                b.mods.alt = true;
            }
        }
    }
    events.extend(sub);
}

fn decode_plain_byte_or_utf8(bytes: &[u8], alt_prefix: bool) -> Option<(WireKeyEvent, usize)> {
    let b = *bytes.first()?;
    let mut mods = KeyMods {
        ctrl: false,
        alt: alt_prefix,
        super_key: false,
        shift: false,
    };

    match b {
        0x00 => {
            mods.ctrl = true;
            return Some((
                WireKeyEvent {
                    chord: KeyChord {
                        mods,
                        key: KeyBase::Space,
                    },
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x09 => {
            let key = KeyBase::Tab;
            let base = legacy_special_base_alias(&key, mods);
            return Some((
                WireKeyEvent {
                    chord: KeyChord { mods, key },
                    base_layout_chord: base,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x0d => {
            let key = KeyBase::Enter;
            let base = legacy_special_base_alias(&key, mods);
            return Some((
                WireKeyEvent {
                    chord: KeyChord { mods, key },
                    base_layout_chord: base,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x7f => {
            let key = KeyBase::Backspace;
            let base = legacy_special_base_alias(&key, mods);
            return Some((
                WireKeyEvent {
                    chord: KeyChord { mods, key },
                    base_layout_chord: base,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x01..=0x1a => {
            mods.ctrl = true;
            let ch = ((b - 1) + b'a') as char;
            return Some((
                WireKeyEvent {
                    chord: KeyChord::from_char_with_mods(mods, ch),
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x1c => {
            // Ctrl + \
            mods.ctrl = true;
            return Some((
                WireKeyEvent {
                    chord: KeyChord::from_char_with_mods(mods, '\\'),
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x1d => {
            // Ctrl + ]
            mods.ctrl = true;
            return Some((
                WireKeyEvent {
                    chord: KeyChord::from_char_with_mods(mods, ']'),
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x1e => {
            // Ctrl + ^
            mods.ctrl = true;
            return Some((
                WireKeyEvent {
                    chord: KeyChord::from_char_with_mods(mods, '^'),
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        0x1f => {
            // Ctrl + / (0x1f in terminals!)
            mods.ctrl = true;
            return Some((
                WireKeyEvent {
                    chord: KeyChord::from_char_with_mods(mods, '/'),
                    base_layout_chord: Some(KeyChord::from_char_with_mods(mods, '_')),
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        b' ' => {
            return Some((
                WireKeyEvent {
                    chord: KeyChord {
                        mods,
                        key: KeyBase::Space,
                    },
                    base_layout_chord: None,
                    kind: WireKeyKind::Press,
                },
                1,
            ));
        }
        _ => {}
    }

    let needed = utf8_char_width(b);
    if bytes.len() < needed {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(&bytes[..needed]) {
        if let Some(ch) = s.chars().next() {
            return Some((
                WireKeyEvent::from_char_and_mods(ch, mods, None, WireKeyKind::Press),
                needed,
            ));
        }
    }
    // Invalid UTF-8 byte: skip 1 byte safely.
    Some((
        WireKeyEvent::from_char_and_mods(
            char::REPLACEMENT_CHARACTER,
            mods,
            None,
            WireKeyKind::Press,
        ),
        1,
    ))
}

fn utf8_char_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if (first & 0xe0) == 0xc0 {
        2
    } else if (first & 0xf0) == 0xe0 {
        3
    } else if (first & 0xf8) == 0xf0 {
        4
    } else {
        1
    }
}

fn decode_ss3(final_b: u8) -> Option<WireKeyEvent> {
    let key = match final_b {
        b'A' => KeyBase::Up,
        b'B' => KeyBase::Down,
        b'C' => KeyBase::Right,
        b'D' => KeyBase::Left,
        b'H' => KeyBase::Home,
        b'F' => KeyBase::End,
        b'P' => KeyBase::F(1),
        b'Q' => KeyBase::F(2),
        b'R' => KeyBase::F(3),
        b'S' => KeyBase::F(4),
        _ => return None,
    };
    Some(WireKeyEvent {
        chord: KeyChord {
            mods: KeyMods::NONE,
            key,
        },
        base_layout_chord: None,
        kind: WireKeyKind::Press,
    })
}

fn decode_kitty_csi_u(params: &str) -> Option<WireKeyEvent> {
    let mut fields = params.split(';');
    let key_field = fields.next()?;
    let (mods, kind) = fields
        .next()
        .map(parse_mod_and_kind)
        .unwrap_or((KeyMods::NONE, WireKeyKind::Press));

    let mut sub = key_field.split(':');
    let code = sub.next()?.parse::<u32>().ok()?;
    let shifted_code = sub
        .next()
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u32>().ok());
    let base_code = sub
        .next()
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u32>().ok())
        .and_then(char::from_u32);

    // Ignore standalone modifier key presses (Left/Right Shift, Control, Alt, Super, Hyper, Meta: 57441..=57454).
    if (57441..=57454).contains(&code) {
        return None;
    }

    // If Shift was pressed and no Ctrl/Alt/Super is held, and Kitty provided the shifted punctuation codepoint
    // (e.g. `47:63` for Shift+`/` -> `'?'`), use the shifted punctuation character directly!
    let effective_code = if mods.shift && !mods.any_chord_mod() {
        if let Some(sc) = shifted_code {
            if let Some(sch) = char::from_u32(sc) {
                if !sch.is_alphabetic() {
                    sc
                } else {
                    code
                }
            } else {
                code
            }
        } else {
            code
        }
    } else {
        code
    };

    key_from_codepoint(effective_code, base_code, mods, kind)
}

fn key_from_codepoint(
    code: u32,
    base_char: Option<char>,
    mut mods: KeyMods,
    kind: WireKeyKind,
) -> Option<WireKeyEvent> {
    let special = match code {
        27 => Some(KeyBase::Esc),
        13 | 57414 => Some(KeyBase::Enter),
        9 => Some(if mods.shift {
            mods.shift = false;
            KeyBase::BackTab
        } else {
            KeyBase::Tab
        }),
        127 | 8 => Some(KeyBase::Backspace),
        32 => Some(KeyBase::Space),
        57348 => Some(KeyBase::Insert),
        57349 => Some(KeyBase::Delete),
        57350 => Some(KeyBase::Left),
        57351 => Some(KeyBase::Right),
        57352 => Some(KeyBase::Up),
        57353 => Some(KeyBase::Down),
        57354 => Some(KeyBase::PageUp),
        57355 => Some(KeyBase::PageDown),
        57356 => Some(KeyBase::Home),
        57357 => Some(KeyBase::End),
        57364..=57375 => Some(KeyBase::F((code - 57364 + 1) as u8)),
        _ => None,
    };

    if let Some(key) = special {
        return Some(WireKeyEvent {
            chord: KeyChord { mods, key },
            base_layout_chord: None,
            kind,
        });
    }

    let ch = char::from_u32(code)?;
    if ch.is_control() {
        return None;
    }
    Some(WireKeyEvent::from_char_and_mods(ch, mods, base_char, kind))
}

fn parse_mod_and_kind(field: &str) -> (KeyMods, WireKeyKind) {
    let mut it = field.split(':');
    let raw_mod = it
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(1)
        .saturating_sub(1);
    let kind = match it.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1) {
        2 => WireKeyKind::Repeat,
        3 => WireKeyKind::Release,
        _ => WireKeyKind::Press,
    };
    let mods = KeyMods {
        shift: (raw_mod & 1) != 0,
        alt: (raw_mod & 2) != 0,
        ctrl: (raw_mod & 4) != 0,
        super_key: (raw_mod & (8 | 16 | 32)) != 0,
    };
    (mods, kind)
}

fn decode_sgr_mouse(sgr: &str, released: bool) -> Option<WireMouseEvent> {
    let mut parts = sgr.split(';');
    let cb = parts.next()?.parse::<u16>().ok()?;
    let col = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);
    let row = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);

    let mods = KeyMods {
        shift: (cb & 4) != 0,
        alt: (cb & 8) != 0,
        ctrl: (cb & 16) != 0,
        super_key: false,
    };

    let kind = if (cb & 64) != 0 {
        if (cb & 1) == 0 {
            WireMouseKind::ScrollUp
        } else {
            WireMouseKind::ScrollDown
        }
    } else {
        let btn = match cb & 3 {
            0 => Some(WireMouseButton::Left),
            1 => Some(WireMouseButton::Middle),
            2 => Some(WireMouseButton::Right),
            _ => None,
        };
        if (cb & 32) != 0 {
            match btn {
                Some(b) => WireMouseKind::Drag(b),
                None => WireMouseKind::Moved,
            }
        } else if released {
            WireMouseKind::Up(btn.unwrap_or(WireMouseButton::Left))
        } else {
            WireMouseKind::Down(btn?)
        }
    };

    Some(WireMouseEvent {
        kind,
        col,
        row,
        mods,
    })
}

fn find_osc_terminator(slice: &[u8]) -> Option<(usize, usize)> {
    for i in 0..slice.len() {
        if slice[i] == 0x07 {
            return Some((i, i + 1));
        }
        if slice[i] == 0x1b && i + 1 < slice.len() && slice[i + 1] == b'\\' {
            return Some((i, i + 2));
        }
    }
    None
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_x11_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let hex = raw.trim().strip_prefix("rgb:")?;
    let mut parts = hex.split('/');
    let parse_comp = |s: &str| -> Option<u8> {
        match s.len() {
            2 => u8::from_str_radix(s, 16).ok(),
            4 => u16::from_str_radix(s, 16).ok().map(|v| (v >> 8) as u8),
            1 => u8::from_str_radix(s, 16).ok().map(|v| (v << 4) | v),
            _ => None,
        }
    };
    let r = parse_comp(parts.next()?)?;
    let g = parse_comp(parts.next()?)?;
    let b = parse_comp(parts.next()?)?;
    Some((r, g, b))
}

// ---------- Inner Terminal Key Encoding ----------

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
        KeyBase::Tab | KeyBase::BackTab => Some(9),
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
