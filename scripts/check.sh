#!/bin/sh
# The checks every change passes (AGENTS.md section 10), the same on every machine and in CI. Stops at the first
# failure. A check whose tool isn't installed is skipped and named at the end: install it and run again before a PR.
set -eu
cd "$(dirname "$0")/.."

skipped=""
have() { cargo "$1" --version >/dev/null 2>&1; }

echo "== fmt"
cargo fmt --all --check
echo "== clippy (all targets, all features)"
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
echo "== tests (doc tests included)"
cargo test --locked --workspace --all-features

if have deny; then
    echo "== cargo deny"
    cargo deny --locked check
else
    skipped="$skipped cargo-deny"
fi
if have hack; then
    echo "== each feature on its own"
    # Dev-dependencies stay in: stripping them (--no-dev-deps) changes the lock file, which --locked refuses.
    cargo hack --locked check --workspace --each-feature
else
    skipped="$skipped cargo-hack"
fi
if have audit; then
    echo "== cargo audit"
    cargo audit
else
    skipped="$skipped cargo-audit"
fi

if [ -n "$skipped" ]; then
    echo "SKIPPED (not installed):$skipped"
    echo "  install with: cargo install --locked$skipped"
    exit 2
fi
echo "all checks passed"
