use nui_carbon::decoration::*;
use nui_carbon::kdl_state::*;
use nui_carbon::lua_plugin::*;
use nui_carbon::model::*;
use nui_carbon::paths::*;
use std::fs;
use std::path::PathBuf;

fn temp_test_dir(tag: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nui-carbon-test-{tag}-{nonce}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn kdl_catalog_and_session_roundtrip_and_invariants() {
    let defs = ContainerDefaults::default();
    let mut sess = SessionState::new_default("dev", "dev-session", "/bin/sh", "/tmp", &defs);
    let uid2 = sess.alloc_uid();
    let tid2 = sess.alloc_terminal_id();
    sess.terminals
        .push(TerminalSpec::new_shell(tid2.clone(), "/bin/sh", "/var"));
    let new_pane = PaneState {
        uid: uid2,
        name: "pane-2".to_string(),
        terminal: tid2,
        pi_session: Some("12345678-1234-1234-1234-123456789abc".to_string()),
        pi_command: Some("pi".to_string()),
    };
    sess.workspaces[0].windows[0].split_pane(1, SplitAxis::Vertical, new_pane);
    sess.validate().expect("valid session");

    let kdl = format_session_kdl(&sess);
    let reparsed = parse_session_kdl(&kdl, &defs).expect("reparse session");
    assert_eq!(reparsed, sess);

    // Invalid active index (0-based instead of 1-based) must be rejected.
    let bad_kdl = kdl.replace("active=1", "active=0");
    assert!(parse_session_kdl(&bad_kdl, &defs).is_err());

    // Catalog with connected client presence roundtrips cleanly.
    let mut cat = CatalogState {
        sessions: vec!["dev".to_string()],
        ..Default::default()
    };
    let mut client = ClientPresence::new("1".to_string(), "dev".to_string(), Some("work".to_string()));
    client.open_drawers.push(Edge::Top);
    client
        .visits
        .on_focus_frame("dev", 1, 1, "dev:ws/win/pane".to_string());
    cat.clients.push(client);

    let cat_kdl = format_catalog_kdl(&cat);
    let parsed_cat = parse_catalog_kdl(&cat_kdl).expect("parse catalog");
    assert_eq!(parsed_cat.catalog.sessions, vec!["dev".to_string()]);
    assert_eq!(parsed_cat.catalog.clients.len(), 1);
    assert_eq!(
        parsed_cat.catalog.clients[0].profile.as_deref(),
        Some("work")
    );
    assert!(parsed_cat.catalog.activities.has_git_status_enabled());
}

#[test]
fn external_invalid_edit_is_detected_and_never_overwritten() {
    let dir = temp_test_dir("ext-edit");
    let defs = ContainerDefaults::default();
    let s_path = dir.join("state.kdl");
    let sess = SessionState::new_default("s1", "s1", "/bin/sh", "/tmp", &defs);

    let mut tracker = TrackedKdlFile::new(s_path.clone());
    tracker
        .write_validated(&format_session_kdl(&sess))
        .expect("initial write");

    // Simulate invalid external edit on disk (empty workspaces / syntax corruption).
    let invalid_user_edit = "session \"s1\" active=99 {\n}\n";
    fs::write(&s_path, invalid_user_edit).unwrap();

    match tracker.check_external(|txt| parse_session_kdl(txt, &defs)) {
        ExternalSync::Invalid(err) => {
            assert!(err.contains("invalid external edit"));
        }
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Attempting to write must refuse to overwrite the user's invalid file!
    assert!(tracker.write_validated(&format_session_kdl(&sess)).is_err());
    let still_on_disk = fs::read_to_string(&s_path).unwrap();
    assert_eq!(still_on_disk, invalid_user_edit);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_monolithic_state_kdl_imports_on_first_start_and_clears_clients() {
    let dir = temp_test_dir("legacy-import");
    let legacy_file = dir.join("state.kdl");
    let global_file = dir.join("global-state.kdl");

    let legacy_kdl = r#"
catalog {
    session "legacy1" name="Legacy" sequence=1 active=1 {
        terminal "1" command="/bin/sh" cwd="/tmp" program="sh" title="" status="running"
        workspace "ws-1" layout="tabs" active=1 {
            window "win-1" layout="tabs" active=1 {
                pane "p-1" uid=1 terminal="1"
            }
        }
    }
    client "stale-99" session="legacy1" {
        navigation #true
    }
}
"#;
    fs::write(&legacy_file, legacy_kdl).unwrap();

    let paths = ResolvedPaths::resolve(Some(&global_file), Some(&dir.join("cfg")), None).unwrap();
    let (catalog, _tracker, sessions) =
        load_or_bootstrap_catalog(&paths).expect("bootstrap from legacy state.kdl");

    assert_eq!(catalog.sessions, vec!["legacy1".to_string()]);
    assert!(
        catalog.clients.is_empty(),
        "disconnected clients must be cleared on restart"
    );
    assert_eq!(sessions.len(), 1);
    assert!(paths.session_state_path("legacy1").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn decoration_precedence_conflicts_and_snapshot_history_rollback() {
    let dir = temp_test_dir("dec-history");
    let gfile = dir.join("decoration.kdl");
    let pfile = dir.join("profiles").join("viewer.kdl");
    let sfile = dir.join("session-dec.kdl");
    fs::create_dir_all(pfile.parent().unwrap()).unwrap();

    // 1. `editor` rejected outside global layer
    assert!(
        parse_decoration_layer("editor \"nvim\"\n", DecorationLayerKind::Profile, &pfile).is_err()
    );
    assert!(
        parse_decoration_layer("editor \"nvim\"\n", DecorationLayerKind::Session, &sfile).is_err()
    );

    // 2. Key conflicts in same mode rejected, reserved `ctrl-alt-space` protected
    let conflict_kdl = r#"
keys {
    fullscreen "ctrl-alt-y"
    detach-pane "ctrl-alt-y"
}
"#;
    assert!(parse_decoration_layer(conflict_kdl, DecorationLayerKind::Global, &gfile).is_err());
    assert!(
        parse_decoration_layer(
            "keys { fullscreen \"ctrl-alt-space\" }",
            DecorationLayerKind::Global,
            &gfile
        )
        .is_err()
    );

    // 3. Snapshot history v1 -> v2 -> delete 0002.kdl -> rolls back to v1!
    fs::write(&gfile, "theme accent=cyan\n").unwrap();
    let s1 = load_static_layer_with_history(&gfile, DecorationLayerKind::Global, true, |_| Ok(()))
        .unwrap();
    assert_eq!(s1.revision, Some(1));
    assert_eq!(s1.layer.theme_accent, Some(ratatui::style::Color::Cyan));

    fs::write(&gfile, "theme accent=\"#ff00aa\"\n").unwrap();
    let s2 = load_static_layer_with_history(&gfile, DecorationLayerKind::Global, true, |_| Ok(()))
        .unwrap();
    assert_eq!(s2.revision, Some(2));
    assert_eq!(
        s2.layer.theme_accent,
        Some(ratatui::style::Color::Rgb(0xff, 0x00, 0xaa))
    );

    // Delete 0002.kdl snapshot without modifying decoration.kdl -> rolls back to 0001.kdl!
    let snap2 = history_dir_for(&gfile).join("0002.kdl");
    assert!(snap2.exists());
    fs::remove_file(&snap2).unwrap();

    let rolled_back =
        load_static_layer_with_history(&gfile, DecorationLayerKind::Global, true, |_| Ok(()))
            .unwrap();
    assert_eq!(rolled_back.revision, Some(1));
    assert_eq!(
        rolled_back.layer.theme_accent,
        Some(ratatui::style::Color::Cyan)
    );

    // 4. Precedence: Global < Profile < Session
    fs::write(&pfile, "mouse outer\ntheme accent=green\n").unwrap();
    fs::write(&sfile, "theme accent=yellow\n").unwrap();
    let pl = parse_decoration_layer(
        &fs::read_to_string(&pfile).unwrap(),
        DecorationLayerKind::Profile,
        &pfile,
    )
    .unwrap();
    let sl = parse_decoration_layer(
        &fs::read_to_string(&sfile).unwrap(),
        DecorationLayerKind::Session,
        &sfile,
    )
    .unwrap();

    let mut eff = EffectiveDecoration::default();
    eff.apply_layer(&rolled_back.layer).unwrap();
    eff.apply_layer(&pl).unwrap();
    eff.apply_layer(&sl).unwrap();
    assert_eq!(eff.mouse, MousePolicy::Outer);
    assert_eq!(eff.theme.accent, ratatui::style::Color::Yellow);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lua_54_plugins_layouts_keys_nui_helpers_and_profile_update_isolation() {
    let dir = temp_test_dir("lua-plugins");
    let global_plugin = dir.join("global.lua");
    let profile_plugin = dir.join("profile.lua");

    fs::write(
        &global_plugin,
        r#"
return {
    layouts = {
        sidebar = function(container)
            local half = math.floor(container.area.width / 2)
            return {
                areas = {
                    { x = container.area.x, y = container.area.y, width = half, height = container.area.height },
                    { x = container.area.x + half, y = container.area.y, width = container.area.width - half, height = container.area.height },
                },
                draw = {
                    { kind = "text", x = container.area.x, y = container.area.y, text = "SIDEBAR", fg = container.theme.accent, bold = true },
                }
            }
        end
    },
    keys = {
        view = {
            ["ctrl-alt-g"] = function(state, client)
                print("hello from view key", client.id)
                state = nui.rename(state, "pane", { session = 1, workspace = 1, window = 1, pane = 1 }, "renamed-by-lua")
                return state
            end
        }
    },
    update = function(state, session_id)
        -- Scoped strictly to state.sessions[1]
        state.sessions[1].name = "hooked-" .. session_id
        return state
    end
}
"#,
    )
    .unwrap();

    // Profile plugin defines an `update` hook that MUST NEVER execute automatically!
    fs::write(
        &profile_plugin,
        r#"
return {
    update = function(state, session_id)
        state.sessions[1].name = "FORBIDDEN-PROFILE-HOOK"
        return state
    end
}
"#,
    )
    .unwrap();

    let mut eff = EffectiveDecoration::default();
    eff.plugins.push(PluginDecl {
        layer: DecorationLayerKind::Global,
        raw_path: "global.lua".to_string(),
        resolved_path: global_plugin,
    });
    eff.plugins.push(PluginDecl {
        layer: DecorationLayerKind::Profile,
        raw_path: "profile.lua".to_string(),
        resolved_path: profile_plugin,
    });

    let engine = LuaPluginEngine::load(&eff).expect("load Lua 5.4 plugins");
    assert!(engine.has_layout("sidebar"));

    // 1. Custom layout computation
    let layout_out = engine
        .compute_layout(
            "sidebar",
            ratatui::layout::Rect::new(0, 0, 80, 24),
            "window",
            1,
            &["p1".to_string(), "p2".to_string()],
            &eff.theme,
        )
        .unwrap()
        .expect("sidebar layout output");
    assert_eq!(layout_out.areas.len(), 2);
    assert_eq!(layout_out.areas[0].unwrap().width, 40);
    assert_eq!(layout_out.draw.len(), 1);

    // 2. View key execution + `nui.rename` + `print(...)` notice capture
    let defs = ContainerDefaults::default();
    let sess = SessionState::new_default("s1", "orig", "/bin/sh", "/tmp", &defs);
    let proj = LuaStateProj {
        active_session: Some(1),
        sessions: vec![project_session(&sess)],
    };
    let client_proj = LuaClientProj {
        id: "7".to_string(),
        session: "s1".to_string(),
        mode: "normal".to_string(),
        navigation: false,
        location: LuaLocationProj {
            session: 1,
            workspace: 1,
            window: 1,
            pane: 1,
        },
    };
    let chord = KeyChord::parse("ctrl-alt-g").unwrap();
    let outcome = engine
        .invoke_key(false, &chord, &proj, &client_proj)
        .unwrap()
        .expect("key matched");
    assert_eq!(
        outcome.notice.as_deref(),
        Some("hello from view key\t7")
    );
    let updated_sess = apply_session_projection(&sess, &outcome.updated_state.unwrap().sessions[0]);
    assert_eq!(
        updated_sess.workspaces[0].windows[0].panes[0].name,
        "renamed-by-lua"
    );

    // 3. Automatic `update` hook runs global hook and ignores profile hook!
    let (after_hook, _) = engine.run_update_hooks(updated_sess).unwrap();
    assert_eq!(after_hook.name, "hooked-s1");

    let _ = fs::remove_dir_all(&dir);
}
