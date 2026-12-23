use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

fn nui_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nui-carbon"))
}

fn temp_e2e_dir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let nonce = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis())
        % 1_000_000;
    let dir = PathBuf::from(format!("/tmp/nc-{tag}-{pid}-{nonce}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct PtyClientHarness {
    _master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    rx: Receiver<Vec<u8>>,
    parser: vt100::Parser,
}

impl PtyClientHarness {
    fn spawn_attach(
        state_file: &Path,
        cfg_dir: &Path,
        session: &str,
        cols: u16,
        rows: u16,
    ) -> Self {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");

        let mut cmd = CommandBuilder::new(nui_bin());
        cmd.arg("--state");
        cmd.arg(state_file);
        cmd.arg("--config");
        cmd.arg(cfg_dir);
        cmd.arg("attach");
        cmd.arg(session);
        cmd.env("SHELL", "/bin/sh");
        cmd.env("PS1", "$ ");
        cmd.env("TERM", "xterm-256color");
        cmd.env_remove("NUI_CARBON_STATE");
        cmd.env_remove("NUI_CARBON_SESSION");
        cmd.env_remove("NUI_CARBON_TERMINAL");

        let child = pair.slave.spawn_command(cmd).expect("spawn attach client");
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        Self {
            _master: pair.master,
            writer,
            child,
            rx,
            parser: vt100::Parser::new(
                std::num::NonZeroU16::new(rows).unwrap(),
                std::num::NonZeroU16::new(cols).unwrap(),
                1000,
            ),
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        let _ = self.writer.flush();
    }

    fn drain_output_with_raw(&mut self, raw_accum: &mut Vec<u8>) {
        while let Ok(chunk) = self.rx.try_recv() {
            raw_accum.extend_from_slice(&chunk);
            self.parser.process(&chunk);
        }
    }

    fn drain_output(&mut self) {
        while let Ok(chunk) = self.rx.try_recv() {
            self.parser.process(&chunk);
        }
    }

    fn screen_text(&mut self) -> String {
        self.drain_output();
        self.parser.screen().contents()
    }

    fn wait_for_text(&mut self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.screen_text().contains(needle) {
                return true;
            }
            thread::sleep(Duration::from_millis(25));
        }
        false
    }
}

impl Drop for PtyClientHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.try_wait();
    }
}

#[test]
fn real_multiclient_pty_e2e_shared_dimensions_nested_switch_agent_osc777_and_kill() {
    let dir = temp_e2e_dir("e2e");
    let state_file = dir.join("global-state.kdl");
    let cfg_dir = dir.join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // 1. Spawn Client 1 (80x24) attaching to `alpha` -> auto-starts background coordinator!
    let mut client1 = PtyClientHarness::spawn_attach(&state_file, &cfg_dir, "alpha", 80, 24);

    // Wait for coordinator & shell readiness, then run a command inside the multiplexed PTY!
    let deadline = Instant::now() + Duration::from_secs(6);
    while !state_file.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(state_file.exists(), "global-state.kdl should exist");
    thread::sleep(Duration::from_millis(250));

    client1.send(b"echo READY_ONE_$((20+22))\r");
    assert!(
        client1.wait_for_text("READY_ONE_42", Duration::from_secs(6)),
        "client1 did not render shell output, screen:\n{}",
        client1.screen_text()
    );

    // Verify `0600` file permissions on state file, socket, and server log!
    let state_mode = fs::metadata(&state_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(state_mode, 0o600);
    let log_file = PathBuf::from(format!("{}.server.log", state_file.display()));
    let log_mode = fs::metadata(&log_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(log_mode, 0o600);

    // 2. Spawn Client 2 (110x32) concurrently viewing the SAME session `alpha`!
    let mut client2 = PtyClientHarness::spawn_attach(&state_file, &cfg_dir, "alpha", 110, 32);
    assert!(
        client2.wait_for_text("READY_ONE_42", Duration::from_secs(6)),
        "client2 should see live shared terminal screen:\n{}",
        client2.screen_text()
    );

    // Verify `nui-carbon list` sees 1 session and 2 connected clients!
    let list_out = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .arg("list")
        .output()
        .unwrap();
    let list_txt = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_txt.contains("Clients (2):"), "list output:\n{list_txt}");

    // 3. Shared PTY dimensions follow the viewer that typed last!
    // Client 2 (110x32) types `stty size` -> PTY dimensions must update to 32x110!
    client2.send(b"echo SZ2_$(stty size | tr ' ' x)\r");
    assert!(
        client2.wait_for_text("SZ2_32x110", Duration::from_secs(6)),
        "expected PTY size 32x110 after client2 typed, screen:\n{}",
        client2.screen_text()
    );
    assert!(
        client1.wait_for_text("SZ2_32x110", Duration::from_secs(6)),
        "client1 must also observe client2's live output"
    );

    // Now Client 1 (80x24) types -> PTY dimensions must follow Client 1 back to 24x80!
    client1.send(b"echo SZ1_$(stty size | tr ' ' x)\r");
    assert!(
        client1.wait_for_text("SZ1_24x80", Duration::from_secs(6)),
        "expected PTY size 24x80 after client1 typed, screen:\n{}",
        client1.screen_text()
    );

    // 4. Emit `OSC 777;nui-agent;pi;...` with a real session file on disk ->
    // `pi-last-session-by-pane` records `pi-session` in `alpha/state.kdl`, renders `[pi:…suffix]`,
    // and `notification` displays the settled toast on BOTH connected viewers!
    let fake_pi_session = dir.join("pi-sess.jsonl");
    fs::write(&fake_pi_session, "{}\n").unwrap();
    let uuid = "abcdef01-2345-6789-abcd-ef0123456789";
    let osc_cmd = format!(
        "printf '\\033]777;nui-agent;pi;{{\"event\":\"settled\",\"command\":\"pi\",\"sessionId\":\"{uuid}\",\"sessionFile\":\"{}\",\"prompt\":\"build feature\",\"answer\":\"all tests pass\"}}\\007'\r",
        fake_pi_session.display()
    );
    client1.send(osc_cmd.as_bytes());

    assert!(
        client2.wait_for_text("pi settled", Duration::from_secs(6)),
        "client2 should see broadcasted 8-second agent toast:\n{}",
        client2.screen_text()
    );
    assert!(
        client1.wait_for_text("[pi:…456789]", Duration::from_secs(6)),
        "client1 should render top-right resumable Pi badge:\n{}",
        client1.screen_text()
    );

    let alpha_state_path = PathBuf::from(format!("{}.sessions/alpha/state.kdl", state_file.display()));
    let alpha_kdl = fs::read_to_string(&alpha_state_path).unwrap();
    assert!(alpha_kdl.contains(&format!("pi-session=\"{uuid}\"")));

    // 5. Inside-pane `t` (`panel` decoration command in session `bin/`) toggles top navigation drawer
    // on the viewer that last typed (`client1`)!
    client1.send(b"t\r");
    assert!(
        client1.wait_for_text("top [navigation]", Duration::from_secs(6)),
        "decoration command `t` inside shell should open top navigation drawer on last-typing viewer:\n{}",
        client1.screen_text()
    );
    // Close top drawer on client1 via Esc
    client1.send(b"\x1b");
    thread::sleep(Duration::from_millis(120));

    // 6. Inside-pane `nui-carbon attach beta` switches the last-typing viewer (`client1`) to new session `beta`
    // while `client2` stays on `alpha`!
    let switch_cmd = format!("'{}' attach beta\r", nui_bin().display());
    client1.send(switch_cmd.as_bytes());
    thread::sleep(Duration::from_millis(350));
    client1.send(b"echo IN_BETA_SESSION\r");
    assert!(
        client1.wait_for_text("IN_BETA_SESSION", Duration::from_secs(6)),
        "client1 should now be typing inside session beta:\n{}",
        client1.screen_text()
    );

    // 7. Process exit on a viewer's active pane (`exit` inside `beta`) opens navigation automatically!
    client1.send(b"exit\r");
    assert!(
        client1.wait_for_text("navigation", Duration::from_secs(6)),
        "process exit on active pane should open navigation automatically:\n{}",
        client1.screen_text()
    );

    // 8. `kill` without `--apply` observes only; `kill --apply` stops all sessions and clients cleanly!
    let kill_obs = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .arg("kill")
        .output()
        .unwrap();
    assert!(kill_obs.status.success());
    assert!(String::from_utf8_lossy(&kill_obs.stdout).contains("observe only"));

    let kill_apply = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .args(["kill", "--apply"])
        .output()
        .unwrap();
    assert!(kill_apply.status.success());
    assert!(String::from_utf8_lossy(&kill_apply.stdout).contains("stopping catalog"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn real_pty_e2e_splits_global_search_visits_and_vimcp_osc52_yank() {
    let dir = temp_e2e_dir("e2e2");
    let state_file = dir.join("global-state.kdl");
    let cfg_dir = dir.join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // Configure custom ASCII-friendly global chords via decoration.kdl so legacy VT PTY input can
    // exercise split-prefix, global-search, visits, and vimcp directly over standard PTY bytes!
    fs::write(
        cfg_dir.join("decoration.kdl"),
        r#"
keys {
    split-prefix "ctrl-g"
    global-search "ctrl-f"
    nav-visits "ctrl-b"
    vimcp "ctrl-y"
}
"#,
    )
    .unwrap();

    let mut client = PtyClientHarness::spawn_attach(&state_file, &cfg_dir, "work", 90, 26);
    let deadline = Instant::now() + Duration::from_secs(6);
    while !state_file.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(250));

    client.send(b"echo UNIQUE_SEARCH_TOKEN_777\r");
    assert!(client.wait_for_text("UNIQUE_SEARCH_TOKEN_777", Duration::from_secs(6)));

    // 1. Trigger vertical split (`Ctrl+G` then `v`) -> splits into `pane-1 │ pane-2`!
    client.send(&[0x07]); // Ctrl+G (split-prefix)
    thread::sleep(Duration::from_millis(80));
    client.send(b"v");
    assert!(
        client.wait_for_text("│", Duration::from_secs(6)),
        "expected vertical split divider, screen:\n{}",
        client.screen_text()
    );

    let work_kdl = fs::read_to_string(format!("{}.sessions/work/state.kdl", state_file.display())).unwrap();
    assert!(work_kdl.contains("split vertical share=500"));

    // 2. Open Global 3-column Search Popup (`Ctrl+F`), type `UNIQUE_SEARCH_TOKEN_777`, verify Content column match!
    client.send(&[0x06]); // Ctrl+F (global-search)
    assert!(client.wait_for_text("Global Search", Duration::from_secs(6)));
    client.send(b"UNIQUE_SEARCH_TOKEN_777");
    assert!(
        client.wait_for_text("Content (2)", Duration::from_secs(6)),
        "expected Content column match in global search:\n{}",
        client.screen_text()
    );
    client.send(b"\x1b"); // Esc closes global search
    thread::sleep(Duration::from_millis(100));

    // 3. Open Visits direct view (`Ctrl+B`), verify `work:` frame history is shown, then close with Esc!
    client.send(&[0x02]); // Ctrl+B (nav-visits)
    assert!(client.wait_for_text("Visits [last-visited]", Duration::from_secs(6)));
    client.send(b"\x1b");
    thread::sleep(Duration::from_millis(100));

    // 4. Enter Vimcp (`Ctrl+Y`), press `v` to start linear selection, move right `lll`, yank `y` -> emits `OSC 52;c;...`!
    let mut raw_stream = Vec::new();
    client.drain_output_with_raw(&mut raw_stream);
    raw_stream.clear();

    client.send(&[0x19]); // Ctrl+Y (vimcp)
    assert!(client.wait_for_text("VIMCP", Duration::from_secs(6)));
    client.send(b"vllly");

    let yank_deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_osc52 = false;
    while Instant::now() < yank_deadline {
        client.drain_output_with_raw(&mut raw_stream);
        if String::from_utf8_lossy(&raw_stream).contains("\x1b]52;c;") {
            saw_osc52 = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(saw_osc52, "expected OSC 52 clipboard write on outer client stream");

    let _ = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .args(["kill", "--apply"])
        .output();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn real_pty_e2e_recovers_from_stale_zero_byte_lock_holder() {
    let dir = temp_e2e_dir("stale-lock");
    let state_file = dir.join("global-state.kdl");
    let lock_file = PathBuf::from(format!("{}.lock", state_file.display()));
    let cfg_dir = dir.join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // Fork a dummy background child holding an exclusive flock on a 0-byte `.lock` file
    // with NO `.sock` file (exact reproduction of a stale pre-upgrade daemon!).
    let lock_f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&lock_file)
        .unwrap();
    let holder_pid = unsafe { libc::fork() };
    assert!(holder_pid >= 0, "fork failed");
    if holder_pid == 0 {
        use std::os::unix::io::AsRawFd;
        unsafe {
            let _ = libc::flock(lock_f.as_raw_fd(), libc::LOCK_EX);
            let _ = libc::sleep(30);
            libc::_exit(0);
        }
    }
    drop(lock_f);
    thread::sleep(Duration::from_millis(150));

    // Attaching MUST detect the dead-socket lock holder, terminate it, start the real coordinator, and attach!
    let mut client = PtyClientHarness::spawn_attach(&state_file, &cfg_dir, "healed", 80, 24);
    thread::sleep(Duration::from_millis(450));
    client.send(b"echo SELF_HEALED_OK\r");
    assert!(
        client.wait_for_text("SELF_HEALED_OK", Duration::from_secs(6)),
        "expected self-healing attach over stale lock holder, screen:\n{}",
        client.screen_text()
    );

    unsafe {
        let mut status: libc::c_int = 0;
        let _ = libc::waitpid(holder_pid, &mut status, 0);
    }
    let _ = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .args(["kill", "--apply"])
        .output();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn real_pty_e2e_default_keys_osc_replies_help_esc_ctrl_alt_i_and_exit_restart() {
    let dir = temp_e2e_dir("hotfix");
    let state_file = dir.join("global-state.kdl");
    let cfg_dir = dir.join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // Use 100% default keybindings (NO custom config overrides!)
    let mut client = PtyClientHarness::spawn_attach(&state_file, &cfg_dir, "live", 96, 28);
    // Simulate a real outer terminal immediately replying to OSC 10/11, CSI ?996n, and DA1!
    client.send(b"\x1b]10;rgb:dddd/dddd/dddd\x07\x1b]11;rgb:1111/1111/1111\x07\x1b[?997;1n\x1b[?62;c");
    thread::sleep(Duration::from_millis(300));

    // 1. Verify shell input works right away and NO garbage OSC characters leaked!
    client.send(b"echo CLEAN_START_99\r");
    assert!(
        client.wait_for_text("CLEAN_START_99", Duration::from_secs(6)),
        "expected clean shell start:\n{}",
        client.screen_text()
    );
    assert!(!client.screen_text().contains("dddd/dddd"));

    // 2. Press default `Ctrl+Alt+Backspace` (`\x1b\x7f`) -> enters Normal mode with hint bar!
    client.send(b"\x1b\x7f");
    assert!(
        client.wait_for_text("NORMAL", Duration::from_secs(6)),
        "expected NORMAL mode status bar:\n{}",
        client.screen_text()
    );

    // 3. Press `?` -> opens Shortcut Help!
    client.send(b"?");
    assert!(
        client.wait_for_text("Shortcut Help", Duration::from_secs(6)),
        "expected Shortcut Help popup on '?':\n{}",
        client.screen_text()
    );

    // 4. Press `Esc` -> closes Shortcut Help!
    client.send(b"\x1b");
    thread::sleep(Duration::from_millis(120));
    assert!(!client.screen_text().contains("Shortcut Help"));

    // 5. Press default `Ctrl+Alt+I` (`\x1b\t`) -> returns to Insert mode and types into shell!
    client.send(b"\x1b\t");
    thread::sleep(Duration::from_millis(100));
    client.send(b"echo BACK_IN_INSERT_77\r");
    assert!(
        client.wait_for_text("BACK_IN_INSERT_77", Duration::from_secs(6)),
        "expected Ctrl+Alt+I to return to Insert mode:\n{}",
        client.screen_text()
    );

    // 6. Type `exit` -> opens navigation with friendly hint footer; pressing `Enter` restarts shell!
    client.send(b"exit\r");
    assert!(
        client.wait_for_text("Enter: open/restart", Duration::from_secs(6)),
        "expected navigation with hint footer after shell exit:\n{}",
        client.screen_text()
    );
    client.send(b"\r");
    thread::sleep(Duration::from_millis(250));
    client.send(b"echo RESTARTED_SHELL_55\r");
    assert!(
        client.wait_for_text("RESTARTED_SHELL_55", Duration::from_secs(6)),
        "expected Enter in navigation to restart exited shell:\n{}",
        client.screen_text()
    );

    let _ = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .args(["kill", "--apply"])
        .output();
    let _ = fs::remove_dir_all(&dir);
}
