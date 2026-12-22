# nui-carbon

A Unix terminal multiplexer derived from authoritative KDL state and layered decoration.

Processes, layouts, and navigation follow state. Runtime observations enter state as facts. Configuration lives separately as **decoration**.

---

## Tech Stack

### Platforms
- **Operating systems:** Linux and macOS

### Languages and Toolchains
- **Rust:**
- **Nushell + `just`:** Task runner, verification suite, semantic version automation, and release packaging scripts.

### Rust Crates
| Area | Crate | Role |
|------|-------|--------------------|------|
| CLI framework | `clap` | Typed CLI flags, subcommands, validation, and help generation |
| TUI rendering | `ratatui` | Server-side frame layout and cell-buffer diff rendering |
| Terminal events | `crossterm` | Raw terminal modes, key/mouse events, and Backend output |
| PTY management | `portable-pty` | Spawning, sizing, and lifecycle management of child PTYs |
| Terminal parser | `vt100` | In-memory VT100/ANSI screen and scrollback emulation |
| State & config | `kdl` | Parsing and formatting KDL state catalogs, sessions, and decoration |
| Plugin runtime | `mlua` | Embedded Lua engine for custom layouts, keys, and hooks |
| Fuzzy search | `nucleo-matcher` | Unicode-aware `fzf`-style fuzzy matching and ranking |
| Serialization | `serde`, `serde_json` | IPC wire messages, Lua state projections, and agent payloads |
| Text metrics | `unicode-segmentation`, `unicode-width` | Grapheme-cluster editing and cell-width alignment |
| OS primitives | `libc` | Signal handling (`SIGTERM`, `SIGINT`, `SIGWINCH`), `setsid`, and pipes |

### Verification, Packaging, and CI/Release
- **Checks:** `cargo test --locked --all-targets -- --test-threads=1` (including real multi-client PTY end-to-end and lifecycle suites) and `cargo clippy --locked --all-targets -- -D warnings`.
- **CI:** GitHub Actions matrix on Ubuntu `22.04` and macOS `15`, plus dedicated Rust minimum-toolchain check.
- **Releases:** Branch `nui-carbon/main`; tags `nui-carbon-<version>`. Publishing a GitHub Release is the sole release trigger: builds and smoke-tests the three target tarballs, attaches `SHA256SUMS`, publishes the crate to `crates.io`, and exposes `package.metadata.binstall` for `cargo-binstall`.

---

## Architecture

1. **Authoritative State vs. Decoration:** State files own sessions, terminals, layouts, splits, drawers, and live client presence. Decoration files own keybindings, editor, theme, icons, mouse policy, gestures, commands, and plugins.
2. **Single Coordinator, Per-Session Owners:** The first client starts one background coordinator per state catalog. Inside that single OS process, each session has one serialized single-writer owner managing its state file and PTY children.
3. **Thin Terminal Clients:** Clients hold no session state, plugins, or child processes. Disconnecting leaves sessions running. Multiple clients can view the same or different sessions concurrently; shared PTY dimensions follow the viewer that typed last.
4. **Local IPC Protocol:** Unix domain socket (`0600`) paired with an exclusive catalog lock file. Length-prefixed (`u32` big-endian, 8 MiB limit) JSON `Request` / `Response` frames. Client and server must match both IPC protocol version and exact binary release. Clients send events (input, negotiated keyboard flags, terminal palette, switch/call/control commands), never replacement states; the server streams rendered frame diffs and screen-mode switches.
5. **Bounded Event Loop:** The coordinator bounds input-queue draining to `16 ms` per redraw and ticks every `250 ms` so bursts of input or scrolling never starve rendering. Slow clients are dropped without blocking session mutation.

---

## Domain Model and KDL State

### Hierarchy
`Catalog -> Session -> Workspace -> Window -> Pane` (every level holds at least one child; indices are 1-based in KDL and Lua).

- **Session:** Owns persistent `Terminal` processes (`id`, `command`, `args`, `cwd`, `pid`, `program`, `title`, `status` in `running | stopped | exited`) and a monotonic `sequence` allocator for stable placement `uid`s.
- **Workspace & Window:** Grouping levels, each with a `layout` strategy (built-in `tabs`, extensible via plugins) and `active` child index.
- **Pane:** Displays one session terminal by `id` (many panes may share a terminal) and carries a stable `uid` plus optional agent metadata (`pi-session`, `pi-command`).
- **Split & Frame:** Windows store optional binary split trees (`split horizontal|vertical share=<1..999>`, default `500`, children `leaf <pane-uid>` or nested `split`). A **frame** is one window layout slot: either a standalone pane or one entire split tree.
- **Container (Drawer):** Edge overlay (`top`, `bottom`, `left`, `right`) outside the workspace tree, containing three rows: session-global terminal tabs, a content surface, and pane-local terminal tabs keyed by pane `uid`.

### File Layout
- **Global catalog:** `$XDG_STATE_HOME/nui-carbon/global-state.kdl` (fallback `~/.local/state/nui-carbon/global-state.kdl`, override `--state` / `NUI_CARBON_STATE`). Stores `session <id>` entries, `activities`, `containers` defaults, and connected `client <id>` presence (`session`, `profile`, `overlays`, `navigation`, `nav-tabs`, `nav-list`, `ls-all`, `visits`, `shelf`, `vimcp`, search popup, `message`). Disconnected clients are cleared on restart.
- **Session state:** `<global.kdl>.sessions/<id>/state.kdl`. Stores `id`, `name`, `sequence`, `active`, `containers` (per-session sizes, focused row, global/local terminal tabs), `terminal` nodes, and `workspace -> window -> pane / split` trees.
- **Session bin:** `<global.kdl>.sessions/<id>/bin` (prepended to `PATH` inside session terminals for decoration commands and agent launchers).
- **Server log:** `<global.kdl>.server.log` (`0600`).

### Persistence Rules
- Single locked writer per file with atomic file replacement.
- External file edits are detected by content comparison before interactive mutations; invalid edits report an error and are never overwritten.
- Removing a session unregisters it from the catalog and stops its owner while keeping `<id>/state.kdl` on disk for recovery. Legacy monolithic `state.kdl` files import automatically on first start.

---

## Layered Decoration (Configuration)

### Precedence
1. **Global:** `$XDG_CONFIG_HOME/nui-carbon/decoration.kdl` (`--config` / `NUI_CARBON_CONFIG`) — loaded on start, explicit `reload`, or fullscreen editor save.
2. **Profile:** `<config>/profiles/<name>.kdl` (`--profile <name>`, per client) — loaded on start or `reload`; decorates only that viewer and never runs automatic `update` hooks.
3. **Session:** `<global.kdl>.sessions/<id>/decoration.kdl` — watched live; overrides all viewer profiles for that session.

Accepted static files record numbered snapshots in `<file>.history/`; the highest valid revision is used, and deleting newer snapshots rolls back. `Ctrl+Alt+,` opens the global config in a private fullscreen editor (`editor "vi"` or `editor "<alias>" shell=#true`); rejected drafts stay in `<config>/.edits/` without affecting the running snapshot.

### Schema
- `editor "<program>" [args...] [shell=#true]` (global layer only)
- `keys { <action> <chord...>; }` — modifiers `ctrl-`, `alt-`, `super-`/`cmd-`, `shift-`; empty action disables it; conflicts in the same mode are rejected. Supports `"container:<name>"` bindings.
- `commands { <action> <name...>; }` — plain executable names written into session `bin/` (default `panel t`), routed to the client that last typed in that terminal.
- `gestures double-escape-ms=300 hold-escape-ms=600` — `0..60000`; `0` disables each gesture independently.
- `native-columns 2 3 4 5 10` — relative widths for `session`, `workspace`, `window`, `pane`, and `preview`.
- `mouse selection | outer` — internal wheel/drag-copy vs. outer terminal mouse handling.
- `theme accent=blue active=green muted=darkgray notice=yellow error=red` — named ratatui colors or `"#rrggbb"`.
- `icons nerd | plain`
- `plugin "<path>"` — accumulated across layers; relative to the declaring decoration file or `~/`.

---

## Interaction, Drawers, Navigation, and Search

### Modes and Core Shortcuts
- **Insert / Normal:** Main panes start in `Insert` mode. `Ctrl+Alt+Backspace` switches to `Normal` mode; `Ctrl+Alt+I` returns to `Insert`; `Alt+Esc` sends raw `Escape` without switching modes.
- **Pass-through:** `Ctrl+Alt+Space` (reserved) forwards all keys and paste directly to the active editor, drawer tab, or pane for that client.
- **Help:** `?` outside `Insert` mode/prompts opens shortcut help with `/` live filtering.
- **Gestures:** Double-pressing (`300 ms`) or holding (`600 ms` via Kitty repeat/release events or auto-repeat fallback) `Ctrl+Alt+Backspace` opens or raises navigation.
- **Splits (`Ctrl+Alt+P` prefix):** `s` horizontal split, `v` vertical split, `h/j/k/l` or arrows move focus, `r` rename, `x` close, `y` copy saved Pi session id. `Ctrl+Alt+Enter` toggles viewer-local fullscreen; `Ctrl+Alt+M` detaches a pane; `m` in native navigation merges a pane into another pane's split. Mouse clicks focus panes/frames; dragging split borders resizes and saves `share`.

### Edge Containers (Drawers) and Direct Views
- **Default placements:**
  - `top` (`height=50`, `shows=navigation`, `Ctrl+Alt+K` or `Ctrl+Alt+Super+Space` / `t`)
  - `bottom` (`height=35`, `shows=visits`, `Ctrl+Alt+J`)
  - `left` (`width=35`, `shows=notifications`, `Ctrl+Alt+H`)
  - `right` (`width=35`, `shows=ls-all`, `Ctrl+Alt+L`)
- **Behavior:** Flush overlays that do not resize underlying panes. Dragging the inner border resizes the drawer in the session file (`1..100%`). Only the front drawer (`▸`, thick accent border) receives input.
- **Three rows (`Tab` / `Shift+Tab`):**
  1. `global`: Session-shared terminal tabs (first tab starts at `/`).
  2. `content`: Assigned surface (`navigation`, `ls-all`, `visits`, `notifications`, or `empty`).
  3. `local`: Pane-owned terminal tabs (first tab starts in the pane's `cwd`, bound to pane `uid`).
  - Terminal rows use `[` / `]` to switch tabs, `a` / `r` / `x` / `s` to add/rename/remove/stop, `K` / `J` or `d` / `p` / `P` to reorder, `Ctrl+Alt+I` / `Ctrl+Alt+Backspace` for Insert/Normal, and wheel or `Ctrl+Alt+PageUp/PageDown` to scroll.
- **Direct fullscreen surfaces:** `Ctrl+Alt+T` (native navigation), `Ctrl+Alt+F` (file tree), `Ctrl+Alt+\` (`ls-all`), `Ctrl+Alt+B` (visits).

### Navigation Tabs, Editing, and Representations
- **Navigation tabs:** `t` new tab, `T` close tab, `{` / `}` or `Alt+Left/Right` switch tabs. Tabs keep independent cursors, representations, and queries while sharing the cut/copy shelf.
- **Tree operations:** `a` adds cascading child levels down to a shell in the hovered `cwd` (grapheme-aware inline editor); `r` renames; `x` removes (cascading empty groups and dropping unreferenced terminals); `s` stops; `Enter` enters or restarts stopped/exited terminals; `Space` marks multiple siblings; `d` cuts (moves live placements within a session); `y` copies (spawns fresh terminals across sessions); `p` / `P` pastes after/before; `q` detaches this client; `Q` stops the entire catalog. Process exit on a viewer's active pane opens navigation automatically.
- **Representations (`[` / `]` cycle):**
  1. `native`: Five columns (`session`, `workspace`, `window`, `pane`, live preview) with inactive folding for sessions/workspaces.
  2. `fs`: Read-only three-column Yazi-style compressed folder tree of active terminals; follows shells live as they `cd`.
  3. `ls-all`: Flat list across all sessions supporting `pane` or `frame` mode (`l`), ascending/descending order (`h`), and two display-width-aligned sort tabs: `fs` (path segment count, then path/name) and `workspace + window`.

### Visits
- Per-client history of up to `20` frames across three `[` / `]` tabs: `last-visited` (manually reorderable with `J` / `K`), `most-visited`, and `long-visited` (accumulated dwell time), paired with a live preview. Focus switches inside the same split frame do not record a new visit.

### Search
- **Navigation search (`/`):** Live fuzzy query across all sessions matching hierarchy names, `cwd`, program, title, command, and arguments. Supports smart case, space-separated `AND`, `|` (`OR`), `'exact`, `^prefix`, `suffix$`, and `!exclude`. First `Enter` freezes the list; `j/k` browses; second `Enter` jumps (resolving by stable session/terminal identity).
- **Global search popup (`Ctrl+Alt+/`):** Three-column overlay (`Name`, `Location`, `Content`) across all sessions and drawer tabs. `Name` and `Location` are fuzzy; `Content` matches literal text across live screens plus `10,000` scrollback rows in memory. `Tab` toggles typing and browsing (`h/l` columns, `j/k` rows, `Enter` open).

---

## Activities, Agents, and Copy Mode

### Catalog Activities
Event-ordered routes inside `catalog { activities { ... } }`:
- **Events:** `pane-created`, `pi-session`, `vimcp`, `vimcp-block`, `vimcp-terminal`, `notice`.
- **Built-ins:** `welcome` (shortcut overlay on new pane placements), `vimcp`, `notification`, `git-status`, `pi-last-session-by-pane`.
- **Scripts:** `activity <Name> script="<path>"` executes asynchronously without blocking later activities, receiving `NUI_CARBON_STATE`, `NUI_CARBON_CONFIG`, `NUI_CARBON_EVENT`, and optional `NUI_CARBON_SESSION`, `NUI_CARBON_PANE`, `NUI_CARBON_TERMINAL`, `NUI_CARBON_PI_COMMAND`, `NUI_CARBON_PI_SESSION_ID`.

### Git Status Worker
- Enabled via `GitStatus` (`builtin=git-status` on `pane-created`). A background worker checks unique pane worktrees every `8` seconds outside the event loop and renders a compact status bar on pane titles/previews (gray unchanged, green added, blue modified, red deleted, yellow conflict, solid staged vs. broken unstaged, `◇`/`◆` clean/dirty submodules). Nothing is written to state files.

### Pi and Noopi Integration
- Session `bin/` launchers for `pi`, `noopi`, and custom `command <name> adapter=pi` entries inject the bundled TypeScript extension (kept first on `PATH` after Nushell config startup as well; `--no-extensions` opts out).
- The extension emits `OSC 777;nui-agent;<provider>;<json>` messages without scraping transcripts.
- **Notifications:** Settled runs display an `8`-second clickable toast (user prompt + answer excerpt) to all viewers in the catalog and append to each viewer's `50`-entry left notification drawer.
- **Resumable session badge:** `pi-last-session-by-pane` records `pi-command` and `pi-session` on panes once a session file exists on disk, rendering `[pi:…suffix]` at the top right. Clicking the badge or pressing `Ctrl+Alt+P` then `y` copies and briefly displays the full id. Launchers translate a leading `--resume|-r <full-uuid>` into `--session <full-uuid>`.

### Vimcp and Mouse Copy
- `Ctrl+Alt+V` freezes the full composed view; `Ctrl+Alt+Shift+V` starts rectangular selection; `Ctrl+Alt+Super+V` freezes the focused pane/tab terminal including `10,000`-row scrollback.
- `h/j/k/l` or arrows move, `v` / `Ctrl+Alt+D` selects linear text, `Shift+V` selects rectangles, `y` copies via `OSC 52` to that viewer's outer terminal, `Esc` clears selection then exits.
- Under `mouse selection`, pointer drag freezes output on button-down, auto-scrolls at top/bottom edges, and copies via `OSC 52` on release.

---

## Terminal Emulation and Outer Terminal Bridge

- **Scrollback:** `10,000` retained rows per main screen; independent scroll offset per viewer per pane; incremental sync of focused terminal scrollback to the outer terminal's main screen (respecting `CSI 3 J` history clear).
- **Keyboard protocols:** Negotiates Kitty keyboard protocol (disambiguate + key event reports) or xterm `modifyOtherKeys` with the outer terminal and tracks requested modes per inner program and main/alternate screen.
- **Layout-independent chords:** Matches `Ctrl`/`Alt`/`Super` shortcuts against base-layout keys reported by the outer terminal so non-Latin layouts keep working.
- **Queries and passthrough:** Forwards focus (`DEC 1004`), palette queries (`OSC 10/11/4`), and color-scheme updates (`CSI ? 996 n`, `DEC 2031`) from the last-typing client; buffers synchronized output (`DEC 2026`, up to `200 ms` / `4 MiB`); forwards `OSC 52` clipboard writes (never reads), `OSC 9` / `777` desktop notices, `OSC 9;4` progress indicators (also surfaced in navigation), unread bells, and focused pane titles; honors full reset (`RIS`).

---

## Lua 5.4 Plugin API

Trusted (unsandboxed) Lua 5.4 modules return a table with optional fields:
- `layouts.<name>(container) -> { areas, draw }` — computes child `Rect` placements and border/bar draw primitives using `container.theme`.
- `keys.view.<key>(state, client)` and `keys.navigate.<key>(state, client) -> state?` — explicit user actions operating on 1-based state projections.
- `update(state, session_id) -> state?` — automatic post-mutation hook (global and session decoration only), scoped strictly to `state.sessions[1]`.
- Global `nui` table provides `shell`, `next_id(state)`, `remove(state, level, location)`, `stop(...)`, `rename(..., name)`, and `enter(state, location)`. `print(...)` sets the viewer notice message.

---

## CLI Specification

Parsed with `clap` (`derive`). Mutating lifecycle operations **observe by default** and require `--apply`.

```text
nui-carbon [--state <global.kdl>] [--config <dir>] [--profile <name>] [--repl] [COMMAND]
```

- `attach [<session>]` — default command; connects to or creates `<session>` (starts coordinator if needed). Inside a pane, switches the viewer that last typed there via `NUI_CARBON_STATE`, `NUI_CARBON_SESSION`, and `NUI_CARBON_TERMINAL`.
- `call <command>` — inside a pane, invokes a decoration command for the last-typing viewer.
- `list` — prints sessions and connected clients without starting a daemon.
- `reload` — validates and reloads global/profile decoration snapshots and Lua plugin sources.
- `config [path | show | init [--apply] | check]` — inspects paths, prints effective/starter config, creates non-destructive drafts, or validates syntax, key conflicts, and plugins.
- `skill` — prints the bundled agent skill Markdown to stdout without writing files.
- `pi-extension` — prints the bundled TypeScript agent notification extension to stdout.
- `server` — runs the catalog coordinator in the foreground.
- `kill [--apply]` — previews or stops all session owners and clients in the selected catalog.
- `install [<version>] [--apply]` — installs into the managed Cargo root without overwriting an existing managed binary.
- `update [<version>] [--apply] [--relaunch]` — installs and verifies the new binary via `cargo install --locked --force` before stopping old servers; `--relaunch` restarts only the current catalog from inside a pane and reopens the initiating viewer in place.
- `uninstall [--apply]` (alias `remove`) — stops servers, unregisters the managed binary, and wipes state, sessions, config, logs, caches, and sockets (protecting home/source directories and unlinking directory symlinks without following them).
- `--repl` — interactive TUI command builder (`j/k` or arrows, `Enter`, `Esc`) requiring explicit lowercase `y` at `Apply? (N/y)` before executing any action.
