---
name: nui-carbon
description: Operate, inspect, configure, and extend the nui-carbon Unix terminal multiplexer via CLI, authoritative KDL state, layered decoration, catalog activities, and Lua 5.4 plugins.
---

# nui-carbon Skill

`nui-carbon` is a Unix terminal multiplexer driven by authoritative KDL v2 state and layered decoration.

## CLI Reference

Mutating lifecycle commands **observe by default** and require `--apply`.

```text
nui-carbon [--state <global.kdl>] [--config <dir>] [--profile <name>] [--repl] [COMMAND]
```

- `nui-carbon attach [<session>]` — Connect to or create `<session>` (starts coordinator if needed). Inside a pane (`NUI_CARBON_STATE`, `NUI_CARBON_SESSION`, `NUI_CARBON_TERMINAL`), switches the viewer that last typed there.
- `nui-carbon call <command>` — Inside a pane, invoke a decoration command (e.g. `t` -> `panel`) for the last-typing viewer.
- `nui-carbon list` — Print sessions and connected clients without starting a daemon.
- `nui-carbon reload` — Validate and reload global/profile decoration snapshots and Lua plugins.
- `nui-carbon config [path | show | init [--apply] | check]` — Inspect paths, print effective config, create non-destructive starter drafts, or validate syntax, key conflicts, and plugins.
- `nui-carbon skill` — Print this bundled skill Markdown to stdout.
- `nui-carbon pi-extension` — Print the bundled TypeScript agent extension to stdout.
- `nui-carbon server` — Run the catalog coordinator in the foreground.
- `nui-carbon kill [--apply]` — Preview or stop all session owners and clients in the catalog.
- `nui-carbon install [<version>] [--apply]` — Install into the managed Cargo root without overwriting an existing binary.
- `nui-carbon update [<version>] [--apply] [--relaunch]` — Install and verify the new binary before stopping old servers (`--relaunch` restarts the current catalog in place).
- `nui-carbon uninstall [--apply]` (alias `remove`) — Stop servers, unregister binary, and safely wipe state/config/logs/sockets.
- `nui-carbon --repl` — Interactive TUI command builder requiring explicit lowercase `y` at `Apply? (N/y)`.

## State and Decoration Files

- **Global catalog:** `$XDG_STATE_HOME/nui-carbon/global-state.kdl` (fallback `~/.local/state/nui-carbon/global-state.kdl`, override `--state` / `NUI_CARBON_STATE`).
- **Session state:** `<global.kdl>.sessions/<id>/state.kdl` (1-based `active` indices; `Catalog -> Session -> Workspace -> Window -> Pane`, every level >= 1 child).
- **Global decoration:** `$XDG_CONFIG_HOME/nui-carbon/decoration.kdl` (`--config` / `NUI_CARBON_CONFIG`).
- **Profile decoration:** `<config>/profiles/<name>.kdl` (`--profile <name>`; viewer-only, never runs `update` hooks).
- **Session decoration:** `<global.kdl>.sessions/<id>/decoration.kdl` (watched live; overrides profiles).
- **Snapshots & drafts:** Accepted static decoration files snapshot to `<file>.history/`; deleting newer snapshots rolls back. Rejected `Ctrl+Alt+,` editor drafts remain in `<config>/.edits/`.

## Key Shortcuts

- **Modes:** `Ctrl+Alt+Backspace` Normal mode (double-press 300ms / hold 600ms opens navigation), `Ctrl+Alt+I` Insert mode, `Alt+Esc` raw Escape, `Ctrl+Alt+Space` pass-through, `?` help (`/` filter).
- **Drawers:** `Ctrl+Alt+K` / `Ctrl+Alt+Super+Space` top (`navigation`), `Ctrl+Alt+J` bottom (`visits`), `Ctrl+Alt+H` left (`notifications`), `Ctrl+Alt+L` right (`ls-all`). `Tab`/`Shift+Tab` cycles `global`, `content`, `local` rows.
- **Direct views:** `Ctrl+Alt+T` native navigation, `Ctrl+Alt+F` `fs` tree, `Ctrl+Alt+\` `ls-all`, `Ctrl+Alt+B` visits, `Ctrl+Alt+/` global 3-column search, `Ctrl+Alt+,` config editor.
- **Splits (`Ctrl+Alt+P`):** `s` horizontal, `v` vertical, `h/j/k/l` focus, `r` rename, `x` close, `y` copy Pi session UUID. `Ctrl+Alt+Enter` viewer fullscreen, `Ctrl+Alt+M` detach pane, `m` in native nav merges pane.
- **Copy (`vimcp`):** `Ctrl+Alt+V` composed view, `Ctrl+Alt+Shift+V` block selection, `Ctrl+Alt+Super+V` focused terminal + 10,000-row scrollback (`v` linear, `Shift+V` block, `y` OSC 52 copy).

## Activities & Pi Integration

- Activities inside `catalog { activities { ... } }` route `pane-created`, `pi-session`, `vimcp`, `vimcp-block`, `vimcp-terminal`, and `notice` to built-ins (`welcome`, `vimcp`, `notification`, `git-status`, `pi-last-session-by-pane`) or async `script="<path>"` workers.
- Session `bin/` launchers inject the bundled Pi extension (`OSC 777;nui-agent;<provider>;<json>`) and translate leading `--resume|-r <full-uuid>` to `--session <full-uuid>`.

## Lua 5.4 Plugins

Plugins declared with `plugin "<path>"` return a table with optional `layouts.<name>(container) -> { areas, draw }`, `keys.view.<key>(state, client)`, `keys.navigate.<key>(state, client)`, and `update(state, session_id)` (global/session layers only), using 1-based indices and the global `nui` helper table (`shell`, `next_id`, `remove`, `stop`, `rename`, `enter`).
