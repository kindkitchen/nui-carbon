use ratatui::style::{Color, Modifier, Style};
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap()
}

pub const SCROLLBACK_LIMIT: usize = 10_000;
pub const SYNC_OUTPUT_TIMEOUT: Duration = Duration::from_millis(200);
pub const SYNC_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024; // 4 MiB

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteQueryKind {
    Foreground,         // OSC 10 ; ?
    Background,         // OSC 11 ; ?
    IndexedColor(u8),   // OSC 4 ; idx ; ?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressIndicator {
    pub state: u8,         // 1=normal, 2=error, 3=indeterminate, 4=paused
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VtSideEffect {
    ReplyToPty(Vec<u8>),
    TitleChanged(String),
    CwdChanged(String),
    Osc52Write {
        selection: String,
        base64_data: String,
    },
    DesktopNotice {
        title: String,
        body: String,
        raw_osc: String,
    },
    ProgressChanged(Option<ProgressIndicator>, String),
    AgentEvent {
        provider: String,
        json: String,
    },
    PaletteQuery(PaletteQueryKind),
    ColorSchemeQuery,
    HistoryCleared,
    Bell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

pub struct TerminalEmulator {
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
    scan_state: ScanState,
    csi_buf: Vec<u8>,
    osc_buf: Vec<u8>,
    // Synchronized output (DEC 2026)
    sync_active: bool,
    sync_started: Option<Instant>,
    sync_pending: Vec<u8>,
    // Modes tracked per inner program & main/alt screen
    main_kitty_stack: Vec<u16>,
    alt_kitty_stack: Vec<u16>,
    modify_other_keys: u8,
    pub wants_focus_events: bool,
    pub bracketed_paste: bool,
    pub wants_color_scheme_updates: bool,
    pub unread_bell: bool,
    pub title: String,
    pub progress: Option<ProgressIndicator>,
    // Monotonic counter incremented when new scrollback lines roll off main screen, reset on CSI 3 J / RIS
    pub history_generation: u64,
    pub prev_available_scrollback: usize,
    pub newly_pushed_scrollback_lines: Vec<String>,
}

impl TerminalEmulator {
    pub fn new(rows: u16, cols: u16) -> Self {
        let r = rows.max(1);
        let c = cols.max(1);
        Self {
            parser: vt100::Parser::new(nz(r), nz(c), SCROLLBACK_LIMIT),
            rows: r,
            cols: c,
            scan_state: ScanState::Ground,
            csi_buf: Vec::new(),
            osc_buf: Vec::new(),
            sync_active: false,
            sync_started: None,
            sync_pending: Vec::new(),
            main_kitty_stack: Vec::new(),
            alt_kitty_stack: Vec::new(),
            modify_other_keys: 0,
            wants_focus_events: false,
            bracketed_paste: false,
            wants_color_scheme_updates: false,
            unread_bell: false,
            title: String::new(),
            progress: None,
            history_generation: 1,
            prev_available_scrollback: 0,
            newly_pushed_scrollback_lines: Vec::new(),
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let r = rows.max(1);
        let c = cols.max(1);
        if (r, c) != (self.rows, self.cols) {
            self.rows = r;
            self.cols = c;
            self.parser.set_size(nz(r), nz(c));
        }
    }

    pub fn is_alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn active_kitty_flags(&self) -> u16 {
        let stack = if self.is_alternate_screen() {
            &self.alt_kitty_stack
        } else {
            &self.main_kitty_stack
        };
        stack.last().copied().unwrap_or(0)
    }

    pub fn modify_other_keys_level(&self) -> u8 {
        self.modify_other_keys
    }

    pub fn available_scrollback(&mut self) -> usize {
        let prev = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(SCROLLBACK_LIMIT);
        let max_sb = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(prev);
        max_sb
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn with_scrollback_offset<R, F: FnOnce(&vt100::Screen, usize) -> R>(
        &mut self,
        offset: usize,
        f: F,
    ) -> R {
        self.parser.screen_mut().set_scrollback(offset);
        let actual = self.parser.screen().scrollback();
        let res = f(self.parser.screen(), actual);
        self.parser.screen_mut().set_scrollback(0);
        res
    }

    /// Flushes buffered `DEC 2026` synchronized output if the `200 ms` deadline has elapsed.
    pub fn check_sync_timeout(&mut self) -> bool {
        if self.sync_active
            && self
                .sync_started
                .is_some_and(|t| t.elapsed() >= SYNC_OUTPUT_TIMEOUT)
        {
            self.flush_sync_buffer();
            true
        } else {
            false
        }
    }

    fn flush_sync_buffer(&mut self) {
        self.sync_active = false;
        self.sync_started = None;
        if !self.sync_pending.is_empty() {
            let pending = std::mem::take(&mut self.sync_pending);
            self.feed_vt100(&pending);
        }
    }

    fn feed_vt100(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.parser.process(bytes);
        if !self.is_alternate_screen() {
            let avail = self.available_scrollback();
            if avail > self.prev_available_scrollback {
                let added = (avail - self.prev_available_scrollback).min(256);
                let cols = self.cols;
                self.parser.screen_mut().set_scrollback(added);
                let rows: Vec<String> = self
                    .parser
                    .screen()
                    .rows(0, cols)
                    .take(added)
                    .collect();
                self.parser.screen_mut().set_scrollback(0);
                for r in rows {
                    if self.newly_pushed_scrollback_lines.len() < 1024 {
                        self.newly_pushed_scrollback_lines.push(r);
                    }
                }
            }
            self.prev_available_scrollback = avail;
        }
    }

    fn emit_to_screen(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.sync_active {
            self.sync_pending.extend_from_slice(bytes);
            if self.sync_pending.len() >= SYNC_OUTPUT_MAX_BYTES {
                self.flush_sync_buffer();
            }
        } else {
            self.feed_vt100(bytes);
        }
    }

    pub fn full_reset_ris(&mut self) {
        self.parser = vt100::Parser::new(nz(self.rows), nz(self.cols), SCROLLBACK_LIMIT);
        self.scan_state = ScanState::Ground;
        self.csi_buf.clear();
        self.osc_buf.clear();
        self.sync_active = false;
        self.sync_started = None;
        self.sync_pending.clear();
        self.main_kitty_stack.clear();
        self.alt_kitty_stack.clear();
        self.modify_other_keys = 0;
        self.wants_focus_events = false;
        self.bracketed_paste = false;
        self.wants_color_scheme_updates = false;
        self.unread_bell = false;
        self.title.clear();
        self.progress = None;
        self.history_generation += 1;
        self.prev_available_scrollback = 0;
        self.newly_pushed_scrollback_lines.clear();
    }

    pub fn clear_scrollback_history(&mut self) {
        if self.is_alternate_screen() {
            return;
        }
        // Rebuild main-screen parser with empty scrollback while preserving current visible contents & cursor.
        let formatted = self.parser.screen().state_formatted();
        let mut fresh = vt100::Parser::new(nz(self.rows), nz(self.cols), SCROLLBACK_LIMIT);
        fresh.process(formatted.as_bytes());
        self.parser = fresh;
        self.history_generation += 1;
        self.prev_available_scrollback = 0;
        self.newly_pushed_scrollback_lines.clear();
    }

    /// Processes incoming raw PTY bytes, extracting protocol side effects and updating screen state.
    pub fn process_bytes(&mut self, data: &[u8]) -> Vec<VtSideEffect> {
        let mut effects = Vec::new();
        let mut passthrough = Vec::with_capacity(data.len());

        for &b in data {
            match self.scan_state {
                ScanState::Ground => match b {
                    0x1b => {
                        if !passthrough.is_empty() {
                            self.emit_to_screen(&passthrough);
                            passthrough.clear();
                        }
                        self.scan_state = ScanState::Esc;
                    }
                    0x07 => {
                        self.unread_bell = true;
                        effects.push(VtSideEffect::Bell);
                        passthrough.push(b);
                    }
                    _ => passthrough.push(b),
                },
                ScanState::Esc => match b {
                    b'[' => {
                        self.csi_buf.clear();
                        self.scan_state = ScanState::Csi;
                    }
                    b']' => {
                        self.osc_buf.clear();
                        self.scan_state = ScanState::Osc;
                    }
                    b'c' => {
                        // RIS: Full Reset!
                        self.full_reset_ris();
                        effects.push(VtSideEffect::HistoryCleared);
                    }
                    _ => {
                        passthrough.push(0x1b);
                        passthrough.push(b);
                        self.scan_state = ScanState::Ground;
                    }
                },
                ScanState::Csi => {
                    self.csi_buf.push(b);
                    if (0x40..=0x7e).contains(&b) {
                        let csi = std::mem::take(&mut self.csi_buf);
                        self.scan_state = ScanState::Ground;
                        let forward = self.handle_csi(&csi, &mut effects);
                        if forward {
                            let mut raw = Vec::with_capacity(2 + csi.len());
                            raw.push(0x1b);
                            raw.push(b'[');
                            raw.extend_from_slice(&csi);
                            self.emit_to_screen(&raw);
                        }
                    } else if self.csi_buf.len() > 256 {
                        self.csi_buf.clear();
                        self.scan_state = ScanState::Ground;
                    }
                }
                ScanState::Osc => match b {
                    0x07 => {
                        let osc = std::mem::take(&mut self.osc_buf);
                        self.scan_state = ScanState::Ground;
                        self.handle_osc(&osc, &mut effects);
                    }
                    0x1b => {
                        self.scan_state = ScanState::OscEsc;
                    }
                    _ => {
                        if self.osc_buf.len() < 1024 * 1024 {
                            self.osc_buf.push(b);
                        }
                    }
                },
                ScanState::OscEsc => {
                    if b == b'\\' {
                        let osc = std::mem::take(&mut self.osc_buf);
                        self.scan_state = ScanState::Ground;
                        self.handle_osc(&osc, &mut effects);
                    } else {
                        self.osc_buf.push(0x1b);
                        self.osc_buf.push(b);
                        self.scan_state = ScanState::Osc;
                    }
                }
            }
        }

        if !passthrough.is_empty() {
            self.emit_to_screen(&passthrough);
        }

        effects
    }

    /// Returns `true` if the CSI sequence should also be forwarded into `vt100::Parser`.
    fn handle_csi(&mut self, csi: &[u8], effects: &mut Vec<VtSideEffect>) -> bool {
        let Some((&final_byte, params_bytes)) = csi.split_last() else {
            return true;
        };
        let Ok(params) = std::str::from_utf8(params_bytes) else {
            return true;
        };

        // CSI 3 J -> Clear scrollback history!
        if final_byte == b'J' && params.trim() == "3" {
            self.clear_scrollback_history();
            effects.push(VtSideEffect::HistoryCleared);
            return false;
        }

        // DEC private modes: CSI ? <nums> h / l
        if (final_byte == b'h' || final_byte == b'l') && params.starts_with('?') {
            let enable = final_byte == b'h';
            for part in params[1..].split(';') {
                if let Ok(mode) = part.parse::<u16>() {
                    match mode {
                        1004 => self.wants_focus_events = enable,
                        2004 => self.bracketed_paste = enable,
                        2026 => {
                            if enable {
                                self.sync_active = true;
                                self.sync_started = Some(Instant::now());
                            } else {
                                self.flush_sync_buffer();
                            }
                            return false;
                        }
                        2031 => self.wants_color_scheme_updates = enable,
                        _ => {}
                    }
                }
            }
            return true;
        }

        // CSI ? 996 n -> Color scheme query!
        if final_byte == b'n' && params == "?996" {
            effects.push(VtSideEffect::ColorSchemeQuery);
            return false;
        }

        // Kitty keyboard protocol: CSI ? u / CSI > flags u / CSI < count u / CSI = flags ; mode u
        if final_byte == b'u' {
            if params == "?" {
                let flags = self.active_kitty_flags();
                effects.push(VtSideEffect::ReplyToPty(
                    format!("\x1b[?{flags}u").into_bytes(),
                ));
                return false;
            }
            if let Some(rest) = params.strip_prefix('>') {
                let flags = rest
                    .split(';')
                    .next()
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(0);
                let stack = self.active_kitty_stack_mut();
                if stack.len() < 32 {
                    stack.push(flags);
                }
                return false;
            }
            if let Some(rest) = params.strip_prefix('<') {
                let count = rest.parse::<usize>().unwrap_or(1).max(1);
                let stack = self.active_kitty_stack_mut();
                for _ in 0..count {
                    let _ = stack.pop();
                }
                return false;
            }
            if let Some(rest) = params.strip_prefix('=') {
                let mut it = rest.split(';');
                let flags = it.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
                let mode = it.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1);
                let stack = self.active_kitty_stack_mut();
                let cur = stack.last().copied().unwrap_or(0);
                let next = match mode {
                    2 => cur | flags,
                    3 => cur & !flags,
                    _ => flags,
                };
                if let Some(top) = stack.last_mut() {
                    *top = next;
                } else {
                    stack.push(next);
                }
                return false;
            }
        }

        // xterm modifyOtherKeys: CSI > 4 ; level m or CSI > 4 m
        if final_byte == b'm' && params.starts_with(">4") {
            let mut it = params[2..].split(';');
            let _ = it.next();
            let level = it.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
            self.modify_other_keys = level;
            return false;
        }

        true
    }

    fn active_kitty_stack_mut(&mut self) -> &mut Vec<u16> {
        if self.parser.screen().alternate_screen() {
            &mut self.alt_kitty_stack
        } else {
            &mut self.main_kitty_stack
        }
    }

    fn handle_osc(&mut self, osc: &[u8], effects: &mut Vec<VtSideEffect>) {
        let Ok(text) = std::str::from_utf8(osc) else {
            return;
        };
        let Some((code_str, rest)) = text.split_once(';') else {
            return;
        };

        match code_str {
            "0" | "2" => {
                self.title = rest.to_string();
                effects.push(VtSideEffect::TitleChanged(self.title.clone()));
            }
            "4" => {
                // OSC 4 ; idx ; ?
                if let Some((idx_s, q)) = rest.split_once(';') {
                    if q.trim() == "?" {
                        if let Ok(idx) = idx_s.trim().parse::<u8>() {
                            effects.push(VtSideEffect::PaletteQuery(
                                PaletteQueryKind::IndexedColor(idx),
                            ));
                        }
                    }
                }
            }
            "7" => {
                if let Some(path) = parse_osc7_file_url(rest) {
                    effects.push(VtSideEffect::CwdChanged(path));
                }
            }
            "9" => {
                // OSC 9 ; 4 ; state [; pct] (progress indicator) vs OSC 9 ; <message> (desktop notice)
                if let Some(after_4) = rest.strip_prefix("4;") {
                    let mut parts = after_4.split(';');
                    let state = parts
                        .next()
                        .and_then(|s| s.trim().parse::<u8>().ok())
                        .unwrap_or(0);
                    let pct = parts
                        .next()
                        .and_then(|s| s.trim().parse::<u8>().ok())
                        .map(|p| p.min(100));
                    self.progress = if state == 0 {
                        None
                    } else {
                        Some(ProgressIndicator {
                            state,
                            percent: pct,
                        })
                    };
                    effects.push(VtSideEffect::ProgressChanged(
                        self.progress,
                        format!("\x1b]9;{rest}\x07"),
                    ));
                } else {
                    effects.push(VtSideEffect::DesktopNotice {
                        title: "Terminal Notice".to_string(),
                        body: rest.to_string(),
                        raw_osc: format!("\x1b]9;{rest}\x07"),
                    });
                }
            }
            "10" => {
                if rest.trim() == "?" {
                    effects.push(VtSideEffect::PaletteQuery(PaletteQueryKind::Foreground));
                }
            }
            "11" => {
                if rest.trim() == "?" {
                    effects.push(VtSideEffect::PaletteQuery(PaletteQueryKind::Background));
                }
            }
            "52" => {
                // OSC 52 ; selection ; data — forwards writes, NEVER reads (`?`)!
                let (sel, payload) = rest.split_once(';').unwrap_or(("c", rest));
                if payload.trim() == "?" {
                    // Explicitly drop OSC 52 clipboard read queries!
                    return;
                }
                effects.push(VtSideEffect::Osc52Write {
                    selection: sel.to_string(),
                    base64_data: payload.to_string(),
                });
            }
            "777" => {
                if let Some(agent_rest) = rest.strip_prefix("nui-agent;") {
                    if let Some((provider, json)) = agent_rest.split_once(';') {
                        effects.push(VtSideEffect::AgentEvent {
                            provider: provider.to_string(),
                            json: json.to_string(),
                        });
                    }
                } else if let Some(notify_rest) = rest.strip_prefix("notify;") {
                    let (title, body) = notify_rest
                        .split_once(';')
                        .unwrap_or(("Notification", notify_rest));
                    effects.push(VtSideEffect::DesktopNotice {
                        title: title.to_string(),
                        body: body.to_string(),
                        raw_osc: format!("\x1b]777;{rest}\x07"),
                    });
                }
            }
            _ => {}
        }
    }

    /// Collects all plain-text rows from oldest retained scrollback (`10,000` rows) down to the bottom of the live screen.
    pub fn collect_all_lines_with_scrollback(&mut self) -> Vec<String> {
        let max_sb = self.available_scrollback();
        let rows = usize::from(self.rows);
        let cols = self.cols;
        let mut all = Vec::with_capacity(max_sb + rows);

        let mut remaining = max_sb;
        while remaining > 0 {
            let chunk = remaining.min(rows);
            self.parser.screen_mut().set_scrollback(remaining);
            for line in self.parser.screen().rows(0, cols).take(chunk) {
                all.push(line);
            }
            remaining -= chunk;
        }
        self.parser.screen_mut().set_scrollback(0);
        for line in self.parser.screen().rows(0, cols) {
            all.push(line);
        }
        all
    }
}

pub fn vt100_color_to_ratatui(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

pub fn vt100_cell_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default()
        .fg(vt100_color_to_ratatui(cell.fgcolor()))
        .bg(vt100_color_to_ratatui(cell.bgcolor()));
    let mut mods = Modifier::empty();
    if cell.bold() {
        mods |= Modifier::BOLD;
    }
    if cell.italic() {
        mods |= Modifier::ITALIC;
    }
    if cell.underline() {
        mods |= Modifier::UNDERLINED;
    }
    if cell.inverse() {
        mods |= Modifier::REVERSED;
    }
    if !mods.is_empty() {
        style = style.add_modifier(mods);
    }
    style
}

fn parse_osc7_file_url(raw: &str) -> Option<String> {
    let after = raw.trim().strip_prefix("file://")?;
    let slash_idx = after.find('/')?;
    let encoded_path = &after[slash_idx..];
    Some(percent_decode(encoded_path))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}
