use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nui_carbon::decoration::KeyChord;
use nui_carbon::key_encode::*;
use nui_carbon::model::*;
use nui_carbon::render::GraphemeEditor;
use nui_carbon::repl::*;
use nui_carbon::search::*;
use nui_carbon::vt_stream::*;

#[test]
fn splits_frames_merge_detach_cascade_and_same_frame_visits() {
    let defs = ContainerDefaults::default();
    let mut sess = SessionState::new_default("s1", "s1", "/bin/sh", "/a", &defs);

    // Initially 1 standalone pane -> 1 frame
    assert_eq!(sess.workspaces[0].windows[0].frames().len(), 1);
    let initial_tok = sess.workspaces[0].windows[0]
        .active_frame()
        .unwrap()
        .frame_token();

    // Split pane 1 vertically -> 2 panes inside 1 split frame!
    let uid2 = sess.alloc_uid();
    let tid2 = sess.alloc_terminal_id();
    sess.terminals
        .push(TerminalSpec::new_shell(tid2.clone(), "/bin/sh", "/b"));
    sess.workspaces[0].windows[0].split_pane(
        1,
        SplitAxis::Vertical,
        PaneState {
            uid: uid2,
            name: "p2".to_string(),
            terminal: tid2,
            pi_session: None,
            pi_command: None,
        },
    );
    assert_eq!(sess.workspaces[0].windows[0].frames().len(), 1);

    // Visits: switching focus between pane 1 and pane 2 inside the SAME split frame
    // MUST NOT record a new visit!
    let mut visits = VisitsState::default();
    let split_tok = sess.workspaces[0].windows[0]
        .active_frame()
        .unwrap()
        .frame_token();
    assert_eq!(initial_tok, split_tok);
    visits.on_focus_frame("s1", split_tok, 1, "p1".to_string());
    assert_eq!(visits.entries.len(), 1);
    assert_eq!(visits.entries[0].visit_count, 1);

    // Focus pane 2 inside same split frame: count stays 1!
    sess.workspaces[0].windows[0].focus_pane_uid(uid2);
    let tok_after = sess.workspaces[0].windows[0]
        .active_frame()
        .unwrap()
        .frame_token();
    visits.on_focus_frame("s1", tok_after, uid2, "p2".to_string());
    assert_eq!(visits.entries.len(), 1);
    assert_eq!(
        visits.entries[0].visit_count, 1,
        "focus switch inside same split frame must not record a new visit"
    );

    // Detach pane 2 (`Ctrl+Alt+M`) -> now 2 standalone frames!
    assert!(sess.workspaces[0].windows[0].detach_pane_from_split(uid2));
    assert_eq!(sess.workspaces[0].windows[0].frames().len(), 2);

    let detached_tok = sess.workspaces[0].windows[0]
        .active_frame()
        .unwrap()
        .frame_token();
    visits.on_focus_frame("s1", detached_tok, uid2, "p2-standalone".to_string());
    assert_eq!(visits.entries.len(), 2);

    // Manual reorder on `last-visited` with J/K + dwell sorting on `long-visited`
    visits.add_dwell(5000);
    visits.cursor = 0;
    visits.move_last_visited(true);
    assert_eq!(visits.entries[0].frame_token, 1);
    assert_eq!(visits.entries[1].frame_token, detached_tok);
    visits.tab = VisitsTab::LongVisited;
    assert_eq!(visits.ordered_for_active_tab()[0].frame_token, detached_tok);

    // Merge pane 2 back into pane 1's split (`m` in native navigation)
    assert!(sess.merge_pane_into_split(uid2, 1, SplitAxis::Horizontal));
    assert_eq!(sess.workspaces[0].windows[0].frames().len(), 1);

    // Remove pane 2 -> drops unreferenced terminal 2!
    sess.workspaces[0].windows[0].remove_pane_uid(uid2);
    let dropped = sess.drop_unreferenced_terminals();
    assert_eq!(dropped.len(), 1);
    assert_eq!(sess.terminals.len(), 1);
}

#[test]
fn navigation_fuzzy_search_operators_and_global_10k_scrollback_search() {
    let candidates = vec![
        SearchCandidate {
            target: StableTarget {
                session_id: "backend".to_string(),
                pane_uid: 1,
                terminal_id: "1".to_string(),
            },
            session_name: "backend".to_string(),
            workspace_name: "api".to_string(),
            window_name: "rust".to_string(),
            pane_name: "CargoServer".to_string(),
            cwd: "/Users/dev/project/server".to_string(),
            program: "cargo".to_string(),
            title: "cargo watch".to_string(),
            command: "zsh".to_string(),
            args: String::new(),
            status: TerminalStatus::Running,
        },
        SearchCandidate {
            target: StableTarget {
                session_id: "frontend".to_string(),
                pane_uid: 2,
                terminal_id: "1".to_string(),
            },
            session_name: "frontend".to_string(),
            workspace_name: "web".to_string(),
            window_name: "vite".to_string(),
            pane_name: "cargosim".to_string(),
            cwd: "/Users/dev/project/web".to_string(),
            program: "node".to_string(),
            title: "vite dev".to_string(),
            command: "zsh".to_string(),
            args: String::new(),
            status: TerminalStatus::Running,
        },
    ];

    // Smart case: `Cargo` (uppercase C) matches `CargoServer` only, while `cargo` matches both!
    assert_eq!(rank_navigation_candidates("Cargo", &candidates).len(), 1);
    assert_eq!(rank_navigation_candidates("cargo", &candidates).len(), 2);

    // Prefix `^back`, suffix `web$`, exact `'watch`, exclude `!vite`, OR `|`
    assert_eq!(rank_navigation_candidates("^back", &candidates).len(), 1);
    assert_eq!(rank_navigation_candidates("web$", &candidates).len(), 1);
    assert_eq!(rank_navigation_candidates("'watch", &candidates).len(), 1);
    assert_eq!(
        rank_navigation_candidates("project !vite", &candidates).len(),
        1
    );
    assert_eq!(
        rank_navigation_candidates("^back | web$", &candidates).len(),
        2
    );

    // Global 3-column search across 10,000 retained scrollback rows in memory!
    let mut emu = TerminalEmulator::new(10, 60);
    emu.process_bytes(b"NEEDLE_AT_VERY_TOP_OF_HISTORY\r\n");
    for i in 0..9_500 {
        emu.process_bytes(format!("filler line {i}\r\n").as_bytes());
    }
    let all_lines = emu.collect_all_lines_with_scrollback();
    assert!(all_lines.len() >= 9_500);

    let sources = vec![GlobalSearchSource {
        jump: GlobalJumpTarget::MainPane {
            session_id: "backend".to_string(),
            pane_uid: 1,
            scrollback_offset: None,
        },
        name_text: "backend:api/rust/CargoServer".to_string(),
        location_text: "/Users/dev/project/server (cargo)".to_string(),
        screen_and_scrollback_lines: all_lines,
        visible_rows: 10,
    }];

    let res = run_global_three_column_search("NEEDLE_AT_VERY_TOP_OF_HISTORY", &sources);
    assert_eq!(res.content_hits.len(), 1);
    match &res.content_hits[0].jump {
        GlobalJumpTarget::MainPane {
            scrollback_offset: Some(off),
            ..
        } => {
            assert!(*off > 9_400, "expected deep scrollback offset, got {off}");
        }
        other => panic!("unexpected jump target: {other:?}"),
    }
}

#[test]
fn vt_stream_osc52_write_only_dec2026_osc777_csi3j_kitty_and_ris() {
    let mut emu = TerminalEmulator::new(8, 40);

    // 1. OSC 52 clipboard read (`?`) MUST BE DROPPED, while write is forwarded!
    let effects_read = emu.process_bytes(b"\x1b]52;c;?\x07");
    assert!(
        effects_read.is_empty(),
        "OSC 52 clipboard read query must never be forwarded"
    );
    let effects_write = emu.process_bytes(b"\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(
        effects_write,
        vec![VtSideEffect::Osc52Write {
            selection: "c".to_string(),
            base64_data: "aGVsbG8=".to_string()
        }]
    );

    // 2. OSC 777 nui-agent message intercepted without writing garbage to screen
    let effects_agent =
        emu.process_bytes(b"\x1b]777;nui-agent;pi;{\"event\":\"settled\"}\x07VISIBLE");
    assert_eq!(
        effects_agent,
        vec![VtSideEffect::AgentEvent {
            provider: "pi".to_string(),
            json: "{\"event\":\"settled\"}".to_string()
        }]
    );
    assert!(emu.collect_all_lines_with_scrollback()[0].contains("VISIBLE"));

    // 3. DEC 2026 synchronized output buffers until `CSI ? 2026 l`
    emu.process_bytes(b"\r\n\x1b[?2026hSYNC_BUFFERED");
    assert!(
        !emu.collect_all_lines_with_scrollback()
            .join("\n")
            .contains("SYNC_BUFFERED"),
        "DEC 2026 output must stay buffered until end marker"
    );
    emu.process_bytes(b"\x1b[?2026l");
    assert!(emu
        .collect_all_lines_with_scrollback()
        .join("\n")
        .contains("SYNC_BUFFERED"));

    // 4. Kitty keyboard protocol stack isolated per main vs alternate screen
    emu.process_bytes(b"\x1b[>3u");
    assert_eq!(emu.active_kitty_flags(), 3);
    emu.process_bytes(b"\x1b[?1049h"); // enter alt screen
    assert_eq!(emu.active_kitty_flags(), 0);
    emu.process_bytes(b"\x1b[>7u");
    assert_eq!(emu.active_kitty_flags(), 7);
    emu.process_bytes(b"\x1b[?1049l"); // leave alt screen -> back to main screen flags=3!
    assert_eq!(emu.active_kitty_flags(), 3);

    // 5. CSI 3 J clears scrollback history
    for _ in 0..30 {
        emu.process_bytes(b"history-row\r\n");
    }
    assert!(emu.available_scrollback() > 0);
    let eff_clear = emu.process_bytes(b"\x1b[3J");
    assert!(eff_clear.contains(&VtSideEffect::HistoryCleared));
    assert_eq!(emu.available_scrollback(), 0);

    // 6. RIS (`ESC c`) full reset
    emu.process_bytes(b"\x1b[?1004h\x1b]9;4;1;50\x07");
    assert!(emu.wants_focus_events);
    assert!(emu.progress.is_some());
    emu.process_bytes(b"\x1bc");
    assert!(!emu.wants_focus_events);
    assert!(emu.progress.is_none());
    assert_eq!(emu.active_kitty_flags(), 0);
}

#[test]
fn non_latin_layout_independent_chords_grapheme_editor_and_repl_strict_y() {
    // Cyrillic 'л' sits on physical US-QWERTY 'k' -> `Ctrl+Alt+л` matches `ctrl-alt-k`!
    let kev = KeyEvent::new(
        KeyCode::Char('л'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    );
    let wire = WireKeyEvent::from_crossterm(kev).unwrap();
    let expected = KeyChord::parse("ctrl-alt-k").unwrap();
    assert!(wire
        .candidate_chords()
        .into_iter()
        .flatten()
        .any(|c| *c == expected));

    // Grapheme-cluster inline editing (`e\u{301}` combining acute accent + multi-codepoint emoji)
    let mut ed = GraphemeEditor::new("a\u{0301}👨‍👩‍👧b");
    assert_eq!(ed.cursor_grapheme, 3);
    ed.backspace(); // removes 'b'
    ed.backspace(); // removes entire ZWJ family emoji in one backspace!
    assert_eq!(ed.text, "a\u{0301}");

    // `--repl` confirmation requires EXPLICIT lowercase `y` (rejects `Y`, `Enter`, `n`)
    let mut repl = ReplState::default();
    // Move to `list` (index 1) and press Enter
    repl.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    repl.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(repl.stage, ReplStage::ConfirmApply);

    // Uppercase `Y` MUST decline!
    let out_upper = repl.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT));
    assert_eq!(out_upper, ReplStepOutcome::Continue);
    assert_eq!(repl.stage, ReplStage::PickCommand);

    // Re-enter confirm and send explicit lowercase `y` -> executes!
    repl.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let out_lower = repl.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(out_lower, ReplStepOutcome::Execute(BuiltReplCommand::List));
}

#[test]
fn tty_input_parser_swallows_osc_replies_and_matches_shifted_question_legacy_and_macos_option() {
    use nui_carbon::decoration::{ActionId, EffectiveDecoration, KeyBase, KeyScope};
    use nui_carbon::ipc::ClientEvent;

    let eff = EffectiveDecoration::default();
    let mut parser = TtyInputParser::new();

    // 1. Outer terminal replies to Kitty + OSC 10/11 + CSI ?997;1n + DA1 must NEVER emit fake key events!
    let evs = parser.feed_bytes(
        b"\x1b[?1u\x1b]10;rgb:dddd/dddd/dddd\x07\x1b]11;rgb:1111/1212/1313\x1b\\\x1b[?997;1n\x1b[?62;4c",
    );
    assert!(parser.kitty_supported);
    assert!(parser.da1_received);
    assert!(
        !evs.iter().any(|e| matches!(e, ClientEvent::Key(_))),
        "terminal query replies must never leak as fake keystrokes: {evs:?}"
    );

    // 2. `?` matches Help whether reported as plain `?`, crossterm `Char('?') + SHIFT`, or Kitty `CSI 47:63;2u`!
    let help_chord = KeyChord::parse("?").unwrap();
    let ct_q = WireKeyEvent::from_crossterm(KeyEvent::new(
        KeyCode::Char('?'),
        KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(ct_q.chord, help_chord);

    let kitty_q = parser.feed_bytes(b"\x1b[47:63;2u");
    match &kitty_q[0] {
        ClientEvent::Key(k) => {
            assert_eq!(eff.match_action(KeyScope::Normal, &k.chord), Some(ActionId::Help));
        }
        other => panic!("expected Key, got {other:?}"),
    }

    // 3. Legacy `\x1b\t` (Ctrl+Alt+I), `\x1b\x7f` (Ctrl+Alt+Backspace), `\x1b\x1f` (Ctrl+Alt+/), `\x1b\x1c` (Ctrl+Alt+\)
    let legacy_evs = parser.feed_bytes(b"\x1b\t\x1b\x7f\x1b\x1f\x1b\x1c");
    assert_eq!(legacy_evs.len(), 4);
    let check_global = |ev: &ClientEvent, expected: ActionId| {
        let ClientEvent::Key(k) = ev else {
            panic!("expected key");
        };
        let found = k
            .candidate_chords()
            .into_iter()
            .flatten()
            .find_map(|c| eff.match_action(KeyScope::Global, c));
        assert_eq!(found, Some(expected));
    };
    check_global(&legacy_evs[0], ActionId::InsertMode);
    check_global(&legacy_evs[1], ActionId::NormalMode);
    check_global(&legacy_evs[2], ActionId::GlobalSearch);
    check_global(&legacy_evs[3], ActionId::NavLsAll);

    // 4. macOS Option-key Unicode character (`ˆ` = Option+I with CONTROL -> Ctrl+Alt+I!)
    let macos_opt_i = WireKeyEvent::from_crossterm(KeyEvent::new(
        KeyCode::Char('ˆ'),
        KeyModifiers::CONTROL,
    ))
    .unwrap();
    let matched_opt = macos_opt_i
        .candidate_chords()
        .into_iter()
        .flatten()
        .find_map(|c| eff.match_action(KeyScope::Global, c));
    assert_eq!(matched_opt, Some(ActionId::InsertMode));

    // 5. Lone `\x1b` flushes cleanly to `KeyBase::Esc` after timeout
    assert!(parser.feed_bytes(b"\x1b").is_empty());
    assert!(parser.has_pending_esc());
    let esc_evs = parser.flush_pending_esc();
    match &esc_evs[0] {
        ClientEvent::Key(k) => assert_eq!(k.chord.key, KeyBase::Esc),
        other => panic!("expected Esc key, got {other:?}"),
    }
}
