use crate::ipc::*;
use crate::key_encode::TtyInputParser;
use crate::paths::{
    find_lock_holder_pids, terminate_pids_gracefully, FileLock, ResolvedPaths,
};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::style::{Attribute, Colors, Print, ResetColor, SetAttribute, SetColors};
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
};
use crossterm::{execute, queue};
use ratatui::style::{Color, Modifier};
use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static SIGWINCH_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigwinch(_sig: libc::c_int) {
    SIGWINCH_FLAG.store(true, Ordering::SeqCst);
}

fn install_sigwinch_handler() {
    unsafe {
        let _ = libc::signal(
            libc::SIGWINCH,
            on_sigwinch as *const () as libc::sighandler_t,
        );
    }
}

pub fn try_connect_raw(paths: &ResolvedPaths) -> Option<UnixStream> {
    UnixStream::connect(paths.socket_path()).ok()
}

pub fn send_control_request(paths: &ResolvedPaths, req: &Request) -> Result<Response, String> {
    let mut stream = UnixStream::connect(paths.socket_path())
        .map_err(|e| format!("coordinator is not running ({e})"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    write_frame_blocking(
        &mut stream,
        &Request::Hello {
            protocol_version: IPC_PROTOCOL_VERSION,
            binary_release: BINARY_RELEASE.to_string(),
            role: HelloRole::Control,
        },
    )
    .map_err(|e| format!("IPC handshake write failed: {e}"))?;
    write_frame_blocking(&mut stream, req).map_err(|e| format!("IPC write failed: {e}"))?;
    let resp: Response =
        read_frame_blocking(&mut stream).map_err(|e| format!("IPC read failed: {e}"))?;
    if let Response::VersionMismatch { message, .. } = resp {
        return Err(message);
    }
    Ok(resp)
}

/// Spawns the background coordinator daemon (`setsid`, logging to `<global.kdl>.server.log` with `0600`)
/// if no coordinator is currently listening for `paths`.
pub fn ensure_coordinator_started(paths: &ResolvedPaths) -> Result<UnixStream, String> {
    if let Some(s) = try_connect_raw(paths) {
        return Ok(s);
    }

    let lock_path = paths.catalog_lock_path();
    if lock_path.exists()
        && FileLock::try_acquire_exclusive(&lock_path)
            .ok()
            .flatten()
            .is_none()
    {
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_millis(250) {
            if let Some(s) = try_connect_raw(paths) {
                return Ok(s);
            }
            thread::sleep(Duration::from_millis(25));
        }
        let stale_pids = find_lock_holder_pids(&lock_path);
        terminate_pids_gracefully(&stale_pids, Duration::from_millis(1500));
    }

    let log_path = paths.server_log_path();
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating state directory: {e}"))?;
    }
    let log_out = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|e| format!("failed opening server log '{}': {e}", log_path.display()))?;
    let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    let log_err = log_out
        .try_clone()
        .map_err(|e| format!("failed cloning server log fd: {e}"))?;

    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--state")
        .arg(&paths.global_state)
        .arg("--config")
        .arg(&paths.config_dir)
        .arg("server")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setsid();
            Ok(())
        });
    }

    let _child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning background coordinator: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(s) = try_connect_raw(paths) {
            return Ok(s);
        }
        thread::sleep(Duration::from_millis(20));
    }

    Err(format!(
        "timed out waiting for coordinator socket '{}' (check '{}')",
        paths.socket_path().display(),
        log_path.display()
    ))
}

struct TtyHandle {
    fd: RawFd,
    _owned_file: Option<File>,
    saved_termios: Option<libc::termios>,
}

impl TtyHandle {
    fn open() -> io::Result<Self> {
        // IMPORTANT (macOS Darwin kernel): NEVER pass `/dev/tty` to `poll(2)` or `kqueue(2)`
        // when `STDIN_FILENO` or `ttyname(STDOUT_FILENO)` (`/dev/ttysXXX`) is available!
        // On macOS XNU, the cloning `/dev/tty` device returns POLLNVAL to `poll(2)` and EINVAL to `kqueue(2)`,
        // whereas the underlying `STDIN_FILENO` / `/dev/ttysXXX` vnode supports `poll(2)` natively!
        let (fd, owned) = if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
            (libc::STDIN_FILENO, None)
        } else if let Some(real_tty_path) = resolve_real_tty_path() {
            let f = OpenOptions::new().read(true).write(true).open(real_tty_path)?;
            let raw = f.as_raw_fd();
            (raw, Some(f))
        } else {
            let f = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
            let raw = f.as_raw_fd();
            (raw, Some(f))
        };

        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        let saved_termios = if unsafe { libc::tcgetattr(fd, &mut orig) } == 0 {
            let mut raw = orig;
            unsafe {
                libc::cfmakeraw(&mut raw);
            }
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Some(orig)
        } else {
            None
        };

        Ok(Self {
            fd,
            _owned_file: owned,
            saved_termios,
        })
    }

    fn has_pollin(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        rc > 0 && (pfd.revents & libc::POLLIN) != 0
    }

    fn read_available(&self, out: &mut Vec<u8>) -> bool {
        let mut chunk = [0u8; 4096];
        let mut any = false;
        while self.has_pollin() {
            let n = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n > 0 {
                any = true;
                out.extend_from_slice(&chunk[..n as usize]);
            } else if n == 0 {
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
        any
    }
}

struct TerminalModeGuard {
    kitty_pushed: bool,
    in_alternate: bool,
    mouse_captured: bool,
}

impl Drop for TtyHandle {
    fn drop(&mut self) {
        if let Some(ref orig) = self.saved_termios {
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSANOW, orig);
            }
        }
    }
}

fn resolve_real_tty_path() -> Option<PathBuf> {
    for candidate_fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        if unsafe { libc::isatty(candidate_fd) } == 1 {
            let ptr = unsafe { libc::ttyname(candidate_fd) };
            if !ptr.is_null() {
                let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
                if !s.is_empty() && s != "/dev/tty" {
                    return Some(PathBuf::from(s));
                }
            }
        }
    }
    None
}

impl TerminalModeGuard {
    fn enter(tty: &TtyHandle, parser: &mut TtyInputParser) -> io::Result<(Self, Vec<ClientEvent>)> {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, EnableBracketedPaste, EnableFocusChange);

        // Probe Kitty keyboard support (`CSI ? u`), foreground/background (`OSC 10/11`),
        // color-scheme (`CSI ? 996 n`), terminated by `DA1` (`CSI c`) so replies arrive in FIFO order
        // and are consumed cleanly BEFORE the main event loop starts!
        let _ = stdout.write_all(b"\x1b[?u\x1b]10;?\x07\x1b]11;?\x07\x1b[?996n\x1b[c");
        let _ = stdout.flush();

        let mut initial_events = Vec::new();
        let probe_deadline = Instant::now() + Duration::from_millis(45);
        let mut raw_in = Vec::new();
        while !parser.da1_received && Instant::now() < probe_deadline {
            let rem_ms = probe_deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(45) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd: tty.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms.max(1)) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                raw_in.clear();
                if tty.read_available(&mut raw_in) {
                    initial_events.extend(parser.feed_bytes(&raw_in));
                }
            } else if rc == 0 {
                break;
            }
        }

        let kitty_supported = parser.kitty_supported || env_hints_kitty_keyboard();
        let mut kitty_pushed = false;
        if kitty_supported
            && execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )
            .is_ok()
        {
            kitty_pushed = true;
        } else {
            let _ = stdout.write_all(b"\x1b[>4;2m");
            let _ = stdout.flush();
        }

        Ok((
            Self {
                kitty_pushed,
                in_alternate: false,
                mouse_captured: false,
            },
            initial_events,
        ))
    }

    fn set_screen_mode(
        &mut self,
        out: &mut impl Write,
        alternate: bool,
        clear_history: bool,
        scrollback_lines: &[String],
        mouse_capture: bool,
    ) -> io::Result<()> {
        if mouse_capture != self.mouse_captured {
            if mouse_capture {
                queue!(out, EnableMouseCapture)?;
            } else {
                queue!(out, DisableMouseCapture)?;
            }
            self.mouse_captured = mouse_capture;
        }

        if alternate != self.in_alternate {
            if alternate {
                queue!(out, EnterAlternateScreen, Clear(ClearType::All))?;
            } else {
                queue!(out, LeaveAlternateScreen)?;
            }
            self.in_alternate = alternate;
        }

        if !self.in_alternate {
            if clear_history {
                out.write_all(b"\x1b[3J")?;
            }
            if !scrollback_lines.is_empty() {
                let (_, rows) = query_tty_size().unwrap_or((80, 24));
                queue!(out, MoveTo(0, rows.saturating_sub(1)), ResetColor)?;
                for line in scrollback_lines {
                    out.write_all(b"\r\n")?;
                    out.write_all(line.trim_end().as_bytes())?;
                }
            }
        }
        out.flush()
    }
}

impl Drop for TerminalModeGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.mouse_captured {
            let _ = execute!(stdout, DisableMouseCapture);
        }
        if self.kitty_pushed {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        } else {
            let _ = stdout.write_all(b"\x1b[>4;0m");
        }
        if self.in_alternate {
            let _ = execute!(stdout, LeaveAlternateScreen);
        }
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            DisableFocusChange,
            ResetColor,
            SetAttribute(Attribute::Reset),
            Show
        );
        let _ = stdout.flush();
    }
}

pub fn run_thin_attach_client(
    paths: &ResolvedPaths,
    target_session: Option<String>,
) -> Result<(), String> {
    let mut stream = ensure_coordinator_started(paths)?;
    install_sigwinch_handler();

    let tty = TtyHandle::open().map_err(|e| format!("failed opening controlling terminal: {e}"))?;
    let mut parser = TtyInputParser::new();
    let (mut guard, initial_events) = TerminalModeGuard::enter(&tty, &mut parser)
        .map_err(|e| format!("failed entering raw terminal mode: {e}"))?;
    let (cols, rows) = query_tty_size().unwrap_or((80, 24));

    write_frame_blocking(
        &mut stream,
        &Request::Hello {
            protocol_version: IPC_PROTOCOL_VERSION,
            binary_release: BINARY_RELEASE.to_string(),
            role: HelloRole::Attach {
                target_session,
                profile: paths.profile_name.clone(),
                cols,
                rows,
                kitty_enabled: guard.kitty_pushed,
                dark_mode: detect_env_dark_mode(),
            },
        },
    )
    .map_err(|e| format!("attach handshake write failed: {e}"))?;

    let first_resp: Response =
        read_frame_blocking(&mut stream).map_err(|e| format!("attach handshake read failed: {e}"))?;
    match first_resp {
        Response::Attached { .. } => {}
        Response::VersionMismatch { message, .. } | Response::Error { message } => {
            return Err(message);
        }
        _ => {}
    }

    let _ = write_frame_blocking(
        &mut stream,
        &Request::Input(ClientEvent::NegotiatedKeyboard {
            kitty_enabled: guard.kitty_pushed,
            modify_other_keys: !guard.kitty_pushed,
        }),
    );
    for ev in initial_events {
        let _ = write_frame_blocking(&mut stream, &Request::Input(ev));
    }

    stream
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;

    let mut writer_out = BufWriter::with_capacity(64 * 1024, io::stdout());
    let mut read_buf = Vec::with_capacity(64 * 1024);
    let mut tty_bytes = Vec::with_capacity(1024);
    let mut tmp = [0u8; 32 * 1024];
    let mut pending_esc_since: Option<Instant> = None;

    loop {
        // 1. Check SIGWINCH resize
        if SIGWINCH_FLAG.swap(false, Ordering::SeqCst) {
            if let Some((nc, nr)) = query_tty_size() {
                send_client_event(&mut stream, ClientEvent::Resize { cols: nc, rows: nr });
            }
        }

        // 2. Drain any ready TTY bytes right away
        tty_bytes.clear();
        if tty.read_available(&mut tty_bytes) {
            for cev in parser.feed_bytes(&tty_bytes) {
                send_client_event(&mut stream, cev);
            }
        }
        if parser.has_pending_esc() {
            let since = *pending_esc_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(25) {
                pending_esc_since = None;
                for cev in parser.flush_pending_esc() {
                    send_client_event(&mut stream, cev);
                }
            }
        } else {
            pending_esc_since = None;
        }

        // 3. Drain non-blocking IPC responses from server
        loop {
            match io::Read::read(&mut stream, &mut tmp) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Ok(()),
            }
        }

        while read_buf.len() >= 4 {
            let len = u32::from_be_bytes([read_buf[0], read_buf[1], read_buf[2], read_buf[3]])
                as usize;
            if len > MAX_FRAME_BYTES {
                return Err("server frame exceeded 8 MiB limit".to_string());
            }
            if read_buf.len() < 4 + len {
                break;
            }
            let payload: Vec<u8> = read_buf.drain(..4 + len).skip(4).collect();
            let Ok(resp) = serde_json::from_slice::<Response>(&payload) else {
                continue;
            };
            match resp {
                Response::Detached { .. } => return Ok(()),
                Response::Error { message } => return Err(message),
                Response::ScreenMode {
                    alternate,
                    clear_history,
                    scrollback_lines,
                    mouse_capture,
                } => {
                    let _ = guard.set_screen_mode(
                        &mut writer_out,
                        alternate,
                        clear_history,
                        &scrollback_lines,
                        mouse_capture,
                    );
                }
                Response::OuterPassthrough { sequence } => {
                    let _ = writer_out.write_all(sequence.as_bytes());
                    let _ = writer_out.flush();
                }
                Response::FrameDiff {
                    full,
                    cells,
                    cursor,
                    title,
                    ..
                } => {
                    let _ = apply_frame_diff(&mut writer_out, full, &cells, cursor, title.as_deref());
                }
                _ => {}
            }
        }

        // 4. Unified `poll(2)` wait on BOTH controlling TTY fd and IPC socket fd!
        let timeout_ms: libc::c_int = if let Some(since) = pending_esc_since {
            Duration::from_millis(25)
                .saturating_sub(since.elapsed())
                .as_millis()
                .max(1) as libc::c_int
        } else {
            50
        };
        let mut pfds = [
            libc::pollfd {
                fd: tty.fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
                revents: 0,
            },
        ];
        unsafe {
            let _ = libc::poll(pfds.as_mut_ptr(), 2, timeout_ms);
        }
    }
}

fn send_client_event(stream: &mut UnixStream, ev: ClientEvent) {
    let _ = stream.set_nonblocking(false);
    let _ = write_frame_blocking(stream, &Request::Input(ev));
    let _ = stream.set_nonblocking(true);
}

fn query_tty_size() -> Option<(u16, u16)> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return Some((ws.ws_col, ws.ws_row));
        }
    }
    terminal::size().ok()
}

fn apply_frame_diff(
    out: &mut impl Write,
    full: bool,
    cells: &[DiffCell],
    cursor: Option<(u16, u16)>,
    title: Option<&str>,
) -> io::Result<()> {
    queue!(out, Hide)?;
    if let Some(t) = title {
        queue!(out, SetTitle(t))?;
    }
    if full {
        queue!(out, ResetColor, SetAttribute(Attribute::Reset), Clear(ClearType::All))?;
    }

    let mut cur_fg: Option<Color> = None;
    let mut cur_bg: Option<Color> = None;
    let mut cur_mods: u16 = u16::MAX;

    for cell in cells {
        if cell.sym.is_empty() {
            continue;
        }
        queue!(out, MoveTo(cell.x, cell.y))?;
        if cell.mods != cur_mods {
            queue!(out, SetAttribute(Attribute::Reset))?;
            cur_fg = None;
            cur_bg = None;
            let m = modifier_from_bits(cell.mods);
            if m.contains(Modifier::BOLD) {
                queue!(out, SetAttribute(Attribute::Bold))?;
            }
            if m.contains(Modifier::DIM) {
                queue!(out, SetAttribute(Attribute::Dim))?;
            }
            if m.contains(Modifier::ITALIC) {
                queue!(out, SetAttribute(Attribute::Italic))?;
            }
            if m.contains(Modifier::UNDERLINED) {
                queue!(out, SetAttribute(Attribute::Underlined))?;
            }
            if m.contains(Modifier::REVERSED) {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            cur_mods = cell.mods;
        }

        let fg: Color = cell.fg.clone().into();
        let bg: Color = cell.bg.clone().into();
        if cur_fg != Some(fg) || cur_bg != Some(bg) {
            queue!(
                out,
                SetColors(Colors {
                    foreground: ratatui_to_crossterm_color(fg),
                    background: ratatui_to_crossterm_color(bg),
                })
            )?;
            if fg == Color::Reset || bg == Color::Reset {
                if fg == Color::Reset && bg == Color::Reset {
                    queue!(out, ResetColor)?;
                } else if fg == Color::Reset {
                    out.write_all(b"\x1b[39m")?;
                } else {
                    out.write_all(b"\x1b[49m")?;
                }
            }
            cur_fg = Some(fg);
            cur_bg = Some(bg);
        }

        queue!(out, Print(&cell.sym))?;
    }

    queue!(out, ResetColor, SetAttribute(Attribute::Reset))?;
    if let Some((cx, cy)) = cursor {
        queue!(out, MoveTo(cx, cy), Show)?;
    }
    out.flush()
}

fn ratatui_to_crossterm_color(c: Color) -> Option<crossterm::style::Color> {
    use crossterm::style::Color as CC;
    match c {
        Color::Reset => None,
        Color::Black => Some(CC::Black),
        Color::Red => Some(CC::DarkRed),
        Color::Green => Some(CC::DarkGreen),
        Color::Yellow => Some(CC::DarkYellow),
        Color::Blue => Some(CC::DarkBlue),
        Color::Magenta => Some(CC::DarkMagenta),
        Color::Cyan => Some(CC::DarkCyan),
        Color::Gray => Some(CC::Grey),
        Color::DarkGray => Some(CC::DarkGrey),
        Color::LightRed => Some(CC::Red),
        Color::LightGreen => Some(CC::Green),
        Color::LightYellow => Some(CC::Yellow),
        Color::LightBlue => Some(CC::Blue),
        Color::LightMagenta => Some(CC::Magenta),
        Color::LightCyan => Some(CC::Cyan),
        Color::White => Some(CC::White),
        Color::Indexed(i) => Some(CC::AnsiValue(i)),
        Color::Rgb(r, g, b) => Some(CC::Rgb { r, g, b }),
    }
}

fn env_hints_kitty_keyboard() -> bool {
    if std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some()
        || std::env::var_os("WEZTERM_PANE").is_some()
    {
        return true;
    }
    if let Ok(tp) = std::env::var("TERM_PROGRAM") {
        let low = tp.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "kitty" | "ghostty" | "wezterm" | "foot" | "rio" | "alacritty"
        ) {
            return true;
        }
    }
    false
}

fn detect_env_dark_mode() -> Option<bool> {
    let val = std::env::var("COLORFGBG").ok()?;
    let bg = val.rsplit(';').next()?.parse::<u8>().ok()?;
    Some(bg < 7 || bg == 8)
}
