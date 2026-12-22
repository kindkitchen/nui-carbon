# Nushell + just task runner for nui-carbon.

set positional-arguments
set script-interpreter := ["nu"]

[private]
[script]
default:
    just --list

# Run full verification suite (clippy + single-threaded all-targets tests).
[script]
verify:
    nu scripts/verify.nu

# Run clippy with -D warnings across all targets.
[script]
clippy:
    cargo clippy --locked --all-targets -- -D warnings

# Run all unit, lifecycle, and multi-client PTY E2E tests.
[script]
test:
    cargo test --locked --all-targets -- --test-threads=1

# Inspect or bump semantic version (`--bump=patch|minor|major` or `--set=<ver>`, observe-by-default, `--apply`).
[script]
version *args:
    def --wrapped main [...args] { nu scripts/version.nu ...$args }

# Build, package, smoke-test release tarball(s), and write SHA256SUMS.
[script]
package *args:
    def --wrapped main [...args] { nu scripts/package.nu ...$args }
