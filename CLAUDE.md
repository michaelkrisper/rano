# rano

Small console editor in Rust, Linux only. Twin of cano (C), same behaviour. Users download static
release binaries or use `cargo install`.

## Commands

```sh
cargo clippy --all-targets -- -D warnings
cargo test                                          # model test
cargo install --path . --root ~/.local --no-track   # build and install
python3 tests/e2e.py ~/.local/bin/rano [test]       # pty tests (~1.5 min, mostly fuzz)
```

## Architecture

- `text.rs` gap buffer, line index and undo; `hl.rs` highlighter table and scanner; `chars.rs`
  width and grapheme clusters; `term.rs` raw mode, input and clipboard; `main.rs` the editor.
- `tests.rs` checks text, undo and highlighter against a naive model; `tests/e2e.py` runs the
  binary in a pty behind a minimal terminal.
- `build.rs` puts the git tag into `--version`.

## Rules

- Keep it small: no replace, multiple files, line wrapping or configuration. `libc` stays the only
  crate.
- UI strings are German, code, comments and docs English. `rustfmt.toml` turns
  rustfmt off, the code keeps the compact style of cano.
- A change in behaviour also goes to cano, together with the same `tests/e2e.py`.

## Workflow

- Every change starts with a GitHub issue. Branch `<issue>-<slug>` from `main`,
  open a PR with `Closes #<issue>`. Never push to `main` directly.
- PRs auto-merge (squash) once CI and the "Linked ticket" check pass; drafts are not merged.
- Versions exist only as git tags `vX.Y.Z`. Every merge to `main` tags the next patch;
  never edit version numbers in files. Minor/major releases: Actions -> Release,
  which also attaches the static binaries.
- Details: CONTRIBUTING.md.
