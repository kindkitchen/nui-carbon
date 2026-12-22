use nui_carbon::paths::ResolvedPaths;
use nui_carbon::pty::sync_session_bin_dir;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;

fn nui_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nui-carbon"))
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nui-carbon-cli-{tag}-{nonce}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_observe_by_default_config_skill_pi_extension_and_offline_list() {
    let dir = temp_test_dir("observe");
    let state_file = dir.join("state").join("global-state.kdl");
    let cfg_dir = dir.join("cfg");

    // 1. `skill` and `pi-extension` print to stdout without creating state/config files
    let skill_out = Command::new(nui_bin())
        .args(["--state"])
        .arg(&state_file)
        .args(["--config"])
        .arg(&cfg_dir)
        .arg("skill")
        .output()
        .unwrap();
    assert!(skill_out.status.success());
    let skill_txt = String::from_utf8_lossy(&skill_out.stdout);
    assert!(skill_txt.contains("name: nui-carbon"));
    assert!(!state_file.exists());
    assert!(!cfg_dir.exists());

    let pi_out = Command::new(nui_bin())
        .arg("pi-extension")
        .output()
        .unwrap();
    assert!(pi_out.status.success());
    let pi_txt = String::from_utf8_lossy(&pi_out.stdout);
    assert!(pi_txt.contains("nui-agent"));
    assert!(pi_txt.contains("agent_settled"));

    // 2. `list` runs offline without starting a daemon
    let list_out = Command::new(nui_bin())
        .arg("--state")
        .arg(&state_file)
        .arg("list")
        .output()
        .unwrap();
    assert!(list_out.status.success());
    assert!(String::from_utf8_lossy(&list_out.stdout).contains("offline"));
    assert!(!state_file.exists(), "list must never start a daemon");

    // 3. `config init` without `--apply` observes only!
    let init_obs = Command::new(nui_bin())
        .arg("--config")
        .arg(&cfg_dir)
        .args(["config", "init"])
        .output()
        .unwrap();
    assert!(init_obs.status.success());
    assert!(!cfg_dir.join("decoration.kdl").exists());

    // 4. `config init --apply` creates `decoration.kdl`; running a second time creates non-destructive `.edits/starter.kdl`!
    let init_apply = Command::new(nui_bin())
        .arg("--config")
        .arg(&cfg_dir)
        .args(["config", "init", "--apply"])
        .output()
        .unwrap();
    assert!(init_apply.status.success());
    assert!(cfg_dir.join("decoration.kdl").exists());

    fs::write(cfg_dir.join("decoration.kdl"), "theme accent=magenta\n").unwrap();
    let init_second = Command::new(nui_bin())
        .arg("--config")
        .arg(&cfg_dir)
        .args(["config", "init", "--apply"])
        .output()
        .unwrap();
    assert!(init_second.status.success());
    assert_eq!(
        fs::read_to_string(cfg_dir.join("decoration.kdl")).unwrap(),
        "theme accent=magenta\n",
        "existing decoration.kdl must not be overwritten by config init --apply"
    );
    assert!(cfg_dir.join(".edits").join("starter.kdl").exists());

    // 5. `config check` passes on valid config and fails on invalid key conflict
    let chk_ok = Command::new(nui_bin())
        .arg("--config")
        .arg(&cfg_dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert!(chk_ok.status.success());

    fs::write(
        cfg_dir.join("decoration.kdl"),
        "keys {\n    fullscreen \"ctrl-alt-z\"\n    detach-pane \"ctrl-alt-z\"\n}\n",
    )
    .unwrap();
    let chk_bad = Command::new(nui_bin())
        .arg("--config")
        .arg(&cfg_dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert!(!chk_bad.status.success());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn session_bin_pi_launcher_extension_injection_and_uuid_resume_translation() {
    let dir = temp_test_dir("pi-launcher");
    let state_file = dir.join("global-state.kdl");
    let cfg_dir = dir.join("cfg");
    let paths = ResolvedPaths::resolve(Some(&state_file), Some(&cfg_dir), None).unwrap();

    let mut cmds = BTreeSet::new();
    cmds.insert("t".to_string());
    let mut adapters = BTreeSet::new();
    adapters.insert("custom-pi".to_string());
    sync_session_bin_dir(&paths, "s1", &cmds, &adapters).unwrap();

    // Create a mock real `pi` binary in a separate directory on PATH that prints received args!
    let mock_bin_dir = dir.join("real-bins");
    fs::create_dir_all(&mock_bin_dir).unwrap();
    let mock_pi = mock_bin_dir.join("pi");
    fs::write(&mock_pi, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
    fs::set_permissions(&mock_pi, fs::Permissions::from_mode(0o755)).unwrap();

    let session_bin = paths.session_bin_dir("s1");
    let combined_path = format!(
        "{}:{}:/usr/bin:/bin",
        session_bin.display(),
        mock_bin_dir.display()
    );
    let wrapper_pi = session_bin.join("pi");

    // 1. Leading `--resume <full-uuid>` translates to `--session <full-uuid>` AND injects `-e <ext.ts>`!
    let uuid = "123e4567-e89b-12d3-a456-426614174000";
    let out1 = Command::new(&wrapper_pi)
        .env("PATH", &combined_path)
        .args(["--resume", uuid, "fix", "bug"])
        .output()
        .unwrap();
    assert!(out1.status.success());
    let lines1: Vec<String> = String::from_utf8_lossy(&out1.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines1[0], "-e");
    assert!(lines1[1].ends_with(".nui-carbon-pi-extension.ts"));
    assert_eq!(&lines1[2..], &["--session", uuid, "fix", "bug"]);

    // 2. `--no-extensions` opts out of `-e` injection!
    let out2 = Command::new(&wrapper_pi)
        .env("PATH", &combined_path)
        .args(["-r", uuid, "--no-extensions"])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let lines2: Vec<String> = String::from_utf8_lossy(&out2.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines2, vec!["--session", uuid, "--no-extensions"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn install_update_and_uninstall_lifecycle_protects_symlinks_and_source_dirs() {
    let dir = temp_test_dir("lifecycle");
    let cargo_root = dir.join("cargo-root");
    let state_dir = dir.join("state").join("nui-carbon");
    let state_file = state_dir.join("global-state.kdl");
    let cfg_dir = dir.join("cfg-link");
    let external_precious = dir.join("precious-target");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&external_precious).unwrap();
    fs::write(external_precious.join("keep.txt"), "DO_NOT_DELETE").unwrap();
    fs::write(&state_file, "catalog {\n}\n").unwrap();

    // Make `cfg_dir` a directory symlink to `external_precious`: `uninstall --apply` MUST unlink
    // the symlink WITHOUT following it and deleting `keep.txt`!
    symlink(&external_precious, &cfg_dir).unwrap();

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_dir = manifest_dir.join("target");

    // 1. `install` without `--apply` observes only
    let obs = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("NUI_CARBON_SOURCE_PATH", &manifest_dir)
        .arg("install")
        .output()
        .unwrap();
    assert!(obs.status.success());
    assert!(!cargo_root.join("bin").join("nui-carbon").exists());

    // 2. `install --apply` installs into managed Cargo root
    let inst = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("NUI_CARBON_SOURCE_PATH", &manifest_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(["install", "--apply"])
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&inst.stderr)
    );
    assert!(cargo_root.join("bin").join("nui-carbon").exists());

    // 3. Second `install --apply` MUST refuse to overwrite existing managed binary!
    let inst_dup = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("NUI_CARBON_SOURCE_PATH", &manifest_dir)
        .args(["install", "--apply"])
        .output()
        .unwrap();
    assert!(!inst_dup.status.success());

    // 4. `update --apply` overwrites via `--force` and verifies binary!
    let upd = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("NUI_CARBON_SOURCE_PATH", &manifest_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .arg("--state")
        .arg(&state_file)
        .args(["update", "--apply"])
        .output()
        .unwrap();
    assert!(
        upd.status.success(),
        "update failed: {}",
        String::from_utf8_lossy(&upd.stderr)
    );

    // 5. `remove --apply` (alias of `uninstall --apply`) unregisters binary, wipes state,
    // and unlinks symlink `cfg_dir` WITHOUT deleting `external_precious/keep.txt`!
    let rem = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .arg("--state")
        .arg(&state_file)
        .arg("--config")
        .arg(&cfg_dir)
        .args(["remove", "--apply"])
        .output()
        .unwrap();
    assert!(rem.status.success());
    assert!(!cargo_root.join("bin").join("nui-carbon").exists());
    assert!(!state_file.exists());
    assert!(fs::symlink_metadata(&cfg_dir).is_err(), "symlink should be unlinked");
    assert!(
        external_precious.join("keep.txt").exists(),
        "directory symlink target must NEVER be traversed during uninstall!"
    );

    // 6. Passing a source repository directory (with `Cargo.toml`) as `--config` MUST be protected!
    let fake_repo = dir.join("source-repo");
    fs::create_dir_all(&fake_repo).unwrap();
    fs::write(fake_repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let rem_protected = Command::new(nui_bin())
        .env("NUI_CARBON_INSTALL_ROOT", &cargo_root)
        .env("XDG_CACHE_HOME", dir.join("cache2"))
        .arg("--state")
        .arg(dir.join("s2.kdl"))
        .arg("--config")
        .arg(&fake_repo)
        .args(["uninstall", "--apply"])
        .output()
        .unwrap();
    assert!(rem_protected.status.success());
    assert!(
        fake_repo.join("Cargo.toml").exists(),
        "source repository directory must NEVER be wiped by uninstall!"
    );

    let _ = fs::remove_dir_all(&dir);
}
