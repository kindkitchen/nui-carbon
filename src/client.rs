use crate::decoration::KeyMods;
use crate::ipc::*;
use crate::key_encode::WireKeyEvent;
use crate::paths::{
    find_lock_holder_pids, terminate_pids_gracefully, FileLock, ResolvedPaths,
};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyboardEnhancementFlags, MouseButton,
    MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::{Attribute, Colors, Print, ResetColor, SetAttribute, SetColors};
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
};
use crossterm::{execute, queue};
use ratatui::style::{Color, Modifier};
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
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

    // Check if an older or socketless coordinator process still holds the catalog lock file.
    let lock_path = paths.catalog_lock_path();
    if lock_path.exists()
        && FileLock::try_acquire_exclusive(&lock_path)
            .ok()
            .flatten()
            .is_none()
    {
        // Give a healthy starting server 250ms to bind its socket first.
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_millis(250) {
            if let Some(s) = try_connect_raw(paths) {
                return Ok(s);
            }
            thread::sleep(Duration::from_millis(25));
        }
        // Socket is still absent while lock is held -> recover stale socketless lock holder.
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

struct TerminalModeGuard {
    kitty_pushed: bool,
    in_alternate: bool,
    mouse_captured: bool,
}

impl TerminalModeGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let kitty_supported = probe_kitty_keyboard_fast();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, EnableBracketedPaste, EnableFocusChange);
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
            // Fallback: negotiate xterm `modifyOtherKeys` level 2!
            let _ = stdout.write_all(b"\x1b[>4;2m");
            let _ = stdout.flush();
        }
        Ok(Self {
            kitty_pushed,
            in_alternate: false,
            mouse_captured: false,
        })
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
                // Respect `CSI 3 J` history clear on outer terminal's main screen!
                out.write_all(b"\x1b[3J")?;
            }
            if !scrollback_lines.is_empty() {
                let (_, rows) = terminal::size().unwrap_or((80, 24));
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
        let _ = terminal::disable_raw_mode();
    }
}

pub fn run_thin_attach_client(
    paths: &ResolvedPaths,
    target_session: Option<String>,
) -> Result<(), String> {
    let mut stream = ensure_coordinator_started(paths)?;
    install_sigwinch_handler();

    let mut guard = TerminalModeGuard::enter()
        .map_err(|e| format!("failed entering raw terminal mode: {e}"))?;
    let (cols, rows) = terminal::size().unwrap_or((80, 24));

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

    stream
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;

    let mut writer_out = BufWriter::with_capacity(64 * 1024, io::stdout());
    let mut read_buf = Vec::with_capacity(64 * 1024);
    let mut tmp = [0u8; 32 * 1024];

    loop {
        // 1. Check SIGWINCH resize
        if SIGWINCH_FLAG.swap(false, Ordering::SeqCst) {
            if let Ok((nc, nr)) = terminal::size() {
                stream.set_nonblocking(false).ok();
                let _ = write_frame_blocking(
                    &mut stream,
                    &Request::Input(ClientEvent::Resize { cols: nc, rows: nr }),
                );
                stream.set_nonblocking(true).ok();
            }
        }

        // 2. Drain outer terminal crossterm events
        while event::poll(Duration::from_millis(0)).unwrap_or(false) {
            if let Ok(ev) = event::read() {
                if let Some(cev) = translate_crossterm_event(ev) {
                    stream.set_nonblocking(false).ok();
                    let _ = write_frame_blocking(&mut stream, &Request::Input(cev));
                    stream.set_nonblocking(true).ok();
                }
            }
        }

        // 3. Drain non-blocking IPC responses from server
        let mut got_server_bytes = false;
        loop {
            match io::Read::read(&mut stream, &mut tmp) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    got_server_bytes = true;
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

        if !got_server_bytes {
            thread::sleep(Duration::from_millis(4));
        }
    }
}

fn translate_crossterm_event(ev: Event) -> Option<ClientEvent> {
    match ev {
        Event::Key(kev) => WireKeyEvent::from_crossterm(kev).map(ClientEvent::Key),
        Event::Paste(text) => Some(ClientEvent::Paste(text)),
        Event::FocusGained => Some(ClientEvent::FocusGained),
        Event::FocusLost => Some(ClientEvent::FocusLost),
        Event::Resize(cols, rows) => Some(ClientEvent::Resize { cols, rows }),
        Event::Mouse(mev) => {
            let mods = KeyMods {
                ctrl: mev.modifiers.contains(event::KeyModifiers::CONTROL),
                alt: mev.modifiers.contains(event::KeyModifiers::ALT),
                super_key: mev.modifiers.contains(event::KeyModifiers::SUPER)
                    || mev.modifiers.contains(event::KeyModifiers::META),
                shift: mev.modifiers.contains(event::KeyModifiers::SHIFT),
            };
            let map_btn = |b: MouseButton| match b {
                MouseButton::Left => WireMouseButton::Left,
                MouseButton::Right => WireMouseButton::Right,
                MouseButton::Middle => WireMouseButton::Middle,
            };
            let kind = match mev.kind {
                MouseEventKind::Down(b) => WireMouseKind::Down(map_btn(b)),
                MouseEventKind::Drag(b) => WireMouseKind::Drag(map_btn(b)),
                MouseEventKind::Up(b) => WireMouseKind::Up(map_btn(b)),
                MouseEventKind::Moved => WireMouseKind::Moved,
                MouseEventKind::ScrollUp => WireMouseKind::ScrollUp,
                MouseEventKind::ScrollDown => WireMouseKind::ScrollDown,
                _ => return None,
            };
            Some(ClientEvent::Mouse(WireMouseEvent {
                kind,
                col: mev.column,
                row: mev.row,
                mods,
            }))
        }
    }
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
            // Wide character trailing continuation cell — already covered by preceding wide glyph.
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

fn probe_kitty_keyboard_fast() -> bool {
    if std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some()
        || std::env::var_os("WEZTERM_PANE").is_some()
    {
        return true;
    }
    if let Ok(tp) = std::env::var("TERM_PROGRAM") {
        let low = tp.to_ascii_lowercase();
        if matches!(low.as_str(), "kitty" | "ghostty" | "wezterm" | "foot" | "rio" | "alacritty") {
            return true;
        }
    }
    false
}

fn detect_env_dark_mode() -> Option<bool> {
    // Standard COLORFGBG heuristic (`fg;bg`, e.g. `15;0` dark vs `0;15` light)
    let val = std::env::var("COLORFGBG").ok()?;
    let bg = val.rsplit(';').next()?.parse::<u8>().ok()?;
    Some(bg < 7 || bg == 8)
}
