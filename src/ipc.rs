use crate::decoration::KeyMods;
use crate::key_encode::WireKeyEvent;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

pub const IPC_PROTOCOL_VERSION: u32 = 1;
pub const BINARY_RELEASE: &str = env!("CARGO_PKG_VERSION");
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024; // 8 MiB limit
pub const MAX_SLOW_CLIENT_QUEUE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireMouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireMouseKind {
    Down(WireMouseButton),
    Drag(WireMouseButton),
    Up(WireMouseButton),
    Moved,
    ScrollUp,
    ScrollDown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireMouseEvent {
    pub kind: WireMouseKind,
    pub col: u16,
    pub row: u16,
    pub mods: KeyMods,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientEvent {
    Key(WireKeyEvent),
    Paste(String),
    Mouse(WireMouseEvent),
    Resize {
        cols: u16,
        rows: u16,
    },
    FocusGained,
    FocusLost,
    NegotiatedKeyboard {
        kitty_enabled: bool,
        modify_other_keys: bool,
    },
    TerminalPalette {
        fg_rgb: Option<(u8, u8, u8)>,
        bg_rgb: Option<(u8, u8, u8)>,
        indexed: Vec<(u8, (u8, u8, u8))>,
        dark_mode: Option<bool>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HelloRole {
    Attach {
        target_session: Option<String>,
        profile: Option<String>,
        cols: u16,
        rows: u16,
        kitty_enabled: bool,
        dark_mode: Option<bool>,
    },
    Control,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Hello {
        protocol_version: u32,
        binary_release: String,
        role: HelloRole,
    },
    Input(ClientEvent),
    SwitchViewerSession {
        from_session: String,
        terminal_id: String,
        target_session: String,
    },
    CallCommand {
        from_session: String,
        terminal_id: String,
        command: String,
        args: Vec<String>,
    },
    List,
    Reload {
        profile: Option<String>,
    },
    Kill {
        apply: bool,
    },
    Detach,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireColor {
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<Color> for WireColor {
    fn from(c: Color) -> Self {
        match c {
            Color::Reset => WireColor::Reset,
            Color::Black => WireColor::Black,
            Color::Red => WireColor::Red,
            Color::Green => WireColor::Green,
            Color::Yellow => WireColor::Yellow,
            Color::Blue => WireColor::Blue,
            Color::Magenta => WireColor::Magenta,
            Color::Cyan => WireColor::Cyan,
            Color::Gray => WireColor::Gray,
            Color::DarkGray => WireColor::DarkGray,
            Color::LightRed => WireColor::LightRed,
            Color::LightGreen => WireColor::LightGreen,
            Color::LightYellow => WireColor::LightYellow,
            Color::LightBlue => WireColor::LightBlue,
            Color::LightMagenta => WireColor::LightMagenta,
            Color::LightCyan => WireColor::LightCyan,
            Color::White => WireColor::White,
            Color::Indexed(i) => WireColor::Indexed(i),
            Color::Rgb(r, g, b) => WireColor::Rgb(r, g, b),
        }
    }
}

impl From<WireColor> for Color {
    fn from(w: WireColor) -> Self {
        match w {
            WireColor::Reset => Color::Reset,
            WireColor::Black => Color::Black,
            WireColor::Red => Color::Red,
            WireColor::Green => Color::Green,
            WireColor::Yellow => Color::Yellow,
            WireColor::Blue => Color::Blue,
            WireColor::Magenta => Color::Magenta,
            WireColor::Cyan => Color::Cyan,
            WireColor::Gray => Color::Gray,
            WireColor::DarkGray => Color::DarkGray,
            WireColor::LightRed => Color::LightRed,
            WireColor::LightGreen => Color::LightGreen,
            WireColor::LightYellow => Color::LightYellow,
            WireColor::LightBlue => Color::LightBlue,
            WireColor::LightMagenta => Color::LightMagenta,
            WireColor::LightCyan => Color::LightCyan,
            WireColor::White => Color::White,
            WireColor::Indexed(i) => Color::Indexed(i),
            WireColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffCell {
    pub x: u16,
    pub y: u16,
    pub sym: String,
    pub fg: WireColor,
    pub bg: WireColor,
    pub mods: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub id: String,
    pub name: String,
    pub workspaces: usize,
    pub windows: usize,
    pub panes: usize,
    pub running_terminals: usize,
    pub total_terminals: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientSummaryDto {
    pub id: String,
    pub session: String,
    pub profile: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Attached {
        client_id: String,
        session_id: String,
    },
    VersionMismatch {
        server_protocol: u32,
        server_release: String,
        message: String,
    },
    Error {
        message: String,
    },
    ScreenMode {
        alternate: bool,
        clear_history: bool,
        scrollback_lines: Vec<String>,
        mouse_capture: bool,
    },
    FrameDiff {
        cols: u16,
        rows: u16,
        full: bool,
        cells: Vec<DiffCell>,
        cursor: Option<(u16, u16)>,
        title: Option<String>,
    },
    OuterPassthrough {
        sequence: String,
    },
    ListReport {
        sessions: Vec<SessionSummaryDto>,
        clients: Vec<ClientSummaryDto>,
    },
    ReloadReport {
        ok: bool,
        message: String,
    },
    KillReport {
        applied: bool,
        sessions_count: usize,
        terminals_count: usize,
        clients_count: usize,
        message: String,
    },
    Ack {
        message: String,
    },
    Detached {
        reason: String,
    },
}

pub fn encode_frame<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "IPC frame size {} exceeds 8 MiB limit ({MAX_FRAME_BYTES})",
                payload.len()
            ),
        ));
    }
    let len = payload.len() as u32;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn write_frame_blocking<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    let frame = encode_frame(msg)?;
    writer.write_all(&frame)?;
    writer.flush()
}

pub fn read_frame_blocking<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("incoming IPC frame length {len} exceeds 8 MiB limit"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// Binds a Unix domain socket with mode `0600` (after unlinking any stale socket file
/// once the caller holds the exclusive catalog lock).
pub fn bind_socket_0600(sock_path: &Path) -> io::Result<UnixListener> {
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    if sock_path.exists() {
        let _ = fs::remove_file(sock_path);
    }
    let listener = UnixListener::bind(sock_path)?;
    fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Non-blocking frame reader + bounded outbound queue for each connected client on the server.
/// If outbound buffered bytes exceed `MAX_SLOW_CLIENT_QUEUE_BYTES`, the slow client is dropped!
pub struct NonBlockingClientConn {
    stream: UnixStream,
    read_buf: Vec<u8>,
    write_queue: VecDeque<Vec<u8>>,
    write_head_offset: usize,
    queued_bytes: usize,
    pub slow_or_closed: bool,
}

impl NonBlockingClientConn {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            read_buf: Vec::with_capacity(4096),
            write_queue: VecDeque::new(),
            write_head_offset: 0,
            queued_bytes: 0,
            slow_or_closed: false,
        })
    }

    pub fn enqueue(&mut self, resp: &Response) -> bool {
        if self.slow_or_closed {
            return false;
        }
        let Ok(frame) = encode_frame(resp) else {
            return false;
        };
        if self.queued_bytes + frame.len() > MAX_SLOW_CLIENT_QUEUE_BYTES {
            self.slow_or_closed = true;
            return false;
        }
        self.queued_bytes += frame.len();
        self.write_queue.push_back(frame);
        let _ = self.flush_nonblocking();
        !self.slow_or_closed
    }

    pub fn flush_nonblocking(&mut self) -> bool {
        while let Some(front) = self.write_queue.front() {
            let slice = &front[self.write_head_offset..];
            match self.stream.write(slice) {
                Ok(0) => {
                    self.slow_or_closed = true;
                    return false;
                }
                Ok(n) => {
                    self.write_head_offset += n;
                    self.queued_bytes = self.queued_bytes.saturating_sub(n);
                    if self.write_head_offset >= front.len() {
                        self.write_queue.pop_front();
                        self.write_head_offset = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.slow_or_closed = true;
                    return false;
                }
            }
        }
        !self.slow_or_closed
    }

    pub fn poll_requests(&mut self) -> Vec<Request> {
        let mut out = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.slow_or_closed = true;
                    break;
                }
                Ok(n) => {
                    self.read_buf.extend_from_slice(&chunk[..n]);
                    if self.read_buf.len() > MAX_FRAME_BYTES + 16 {
                        self.slow_or_closed = true;
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.slow_or_closed = true;
                    break;
                }
            }
        }

        while self.read_buf.len() >= 4 {
            let len = u32::from_be_bytes([
                self.read_buf[0],
                self.read_buf[1],
                self.read_buf[2],
                self.read_buf[3],
            ]) as usize;
            if len > MAX_FRAME_BYTES {
                self.slow_or_closed = true;
                self.read_buf.clear();
                break;
            }
            if self.read_buf.len() < 4 + len {
                break;
            }
            let payload: Vec<u8> = self.read_buf.drain(..4 + len).skip(4).collect();
            match serde_json::from_slice::<Request>(&payload) {
                Ok(req) => out.push(req),
                Err(_) => {
                    self.slow_or_closed = true;
                    break;
                }
            }
        }
        out
    }
}

/// Computes cell-buffer diff between `prev` and `curr` Ratatui buffers.
pub fn diff_ratatui_buffers(prev: Option<&Buffer>, curr: &Buffer) -> (bool, Vec<DiffCell>) {
    let area = curr.area;
    let full = prev.is_none_or(|p| p.area != area);
    let mut cells = Vec::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let c = &curr[(area.x + x, area.y + y)];
            let changed = match prev {
                Some(p) if !full => &p[(p.area.x + x, p.area.y + y)] != c,
                _ => true,
            };
            if changed {
                cells.push(DiffCell {
                    x,
                    y,
                    sym: c.symbol().to_string(),
                    fg: WireColor::from(c.fg),
                    bg: WireColor::from(c.bg),
                    mods: c.modifier.bits(),
                });
            }
        }
    }
    (full, cells)
}

pub fn modifier_from_bits(bits: u16) -> Modifier {
    Modifier::from_bits_truncate(bits)
}
