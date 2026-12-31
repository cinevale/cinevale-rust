#!/bin/sh
# The checks every change passes (AGENTS.md section 10), the same on every machine and in CI. Stops at the first
# failure. A check whose tool isn't installed is skipped and named at the end: install it and run again before a PR.
set -eu
cd "$(dirname "$0")/.."

skipped=""
missing=""
have() { cargo "$1" --version >/dev/null 2>&1; }

echo "== fmt"
cargo fmt --all --check
echo "== clippy (all targets, all features)"
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
echo "== tests (doc tests included)"
# The end-to-end tests drive the real app and need a display. Where there is one, they must run (not skip); on Linux
# without one, they run under a virtual X server (xvfb-run) when it's installed, and are named as skipped otherwise.
if [ "$(uname -s)" = Linux ] && [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    if command -v xvfb-run >/dev/null 2>&1; then
        CV_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --locked --workspace --all-features
    else
        cargo test --locked --workspace --all-features
        missing="$missing xvfb-run"
    fi
else
    CV_REQUIRE_DISPLAY=1 cargo test --locked --workspace --all-features
fi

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

if [ -n "$skipped" ] || [ -n "$missing" ]; then
    echo "SKIPPED (not installed):$skipped$missing"
    [ -z "$skipped" ] || echo "  install with: cargo install --locked$skipped"
    [ -z "$missing" ] || echo "  the end-to-end tests didn't run: install your system's xvfb package (it has xvfb-run)"
    exit 2
fi
echo "all checks passed"
