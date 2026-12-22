#!/usr/bin/env nu

const root = path self ..

def main [] {
    cd $root
    print -e "==> Running cargo clippy --locked --all-targets -- -D warnings"
    cargo clippy --locked --all-targets -- -D warnings

    print -e "==> Running cargo test --locked --all-targets -- --test-threads=1"
    cargo test --locked --all-targets -- --test-threads=1

    print -e "==> Verification passed."
}
