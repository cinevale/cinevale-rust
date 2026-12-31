# Cinevale

A video player. Everything beyond the player is a build feature you choose when you build it; a part you leave out
isn't in the program at all. Free software under the GPL-3.0; source only, you build it yourself.

**Status: early.** This is a new program written in Rust. Today it opens an empty window; the parts arrive one by one.

## Building

```sh
cargo build --release          # the player
./target/release/cinevale
```

Build features will be listed here as they land (`cargo build --release --features ...`).

On macOS no Xcode is needed: the Command Line Tools are enough (GPUI's shaders are compiled when the app starts).

## Developing

Read `AGENTS.md` first: the rules every change follows. `scripts/check.sh` runs every check a change must pass.
