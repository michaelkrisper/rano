# rano

[![CI](https://github.com/michaelkrisper/rano/actions/workflows/ci.yml/badge.svg)](https://github.com/michaelkrisper/rano/actions/workflows/ci.yml)
[![Version](https://img.shields.io/github/v/tag/michaelkrisper/rano?sort=semver&label=version)](https://github.com/michaelkrisper/rano/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A small, fast console editor with the keys everybody knows, written in Rust. The twin of
[cano](https://github.com/michaelkrisper/cano) (C). The only dependency is the `libc` crate.

**rano is no longer developed.** It works and behaves like cano as of December 2026; new
features and fixes go into [cano](https://github.com/michaelkrisper/cano).

![rano editing a C file](docs/screenshot.png)

## Install

Static binaries for Linux (x86_64 and aarch64) are attached to every
[release](https://github.com/michaelkrisper/rano/releases/latest):

```sh
curl -fL --create-dirs -o ~/.local/bin/rano \
  https://github.com/michaelkrisper/rano/releases/latest/download/rano-$(uname -m)-linux
chmod +x ~/.local/bin/rano
```

Or from source: `cargo install --git https://github.com/michaelkrisper/rano`.

## Use

```sh
rano file
rano +120 file      # or file:120
```

| Key | |
| --- | --- |
| ^S ^Q | save, quit |
| ^C ^X ^V | clipboard of the desktop; without a selection the whole line |
| ^Z ^Y | undo, redo |
| ^F | search, again for the next hit, arrow up for the previous one; a capital letter makes it case-sensitive |
| ^A | select all |
| Tab, Shift+Tab | indent, unindent (selected lines) |
| Shift+arrows, mouse | select |

- Highlights C/C++, Rust, Python, JavaScript/TypeScript, Java, Kotlin, C#, Swift, Go, shell,
  Lua, SQL, HTML/XML, CSS, JSON, YAML, TOML/INI, Markdown, Makefiles, diffs and commit messages.
- Clipboard: OSC 52 in both directions, so the terminal must support it (tested with foot).
  It should also work under sudo and over ssh, which is not tested yet. If the terminal does
  not answer, ^V pastes what was copied in rano.
- Saving goes through a temporary file and a rename; hard links, ACLs and foreign owners
  are written in place. A file changed by someone else meanwhile is not overwritten
  without asking.
- If the terminal disappears, unsaved text ends up in `<file>.rano-save`.
- Left out on purpose: replace, several files, line wrapping, configuration.

## Speed

Measured on an i5-4258U, 50x160 terminal, dynamically linked, against cano and nano 9.4
with syntax files:

| | rano | cano | nano |
| --- | --- | --- | --- |
| start, 64 KB C file | 2.6 ms | 2.7 ms | 24 ms |
| memory of its own (PSS) | 0.8 MB | 0.4 MB | 5.0 MB |
| CPU per key | 0.11 ms | 0.11 ms | 0.59 ms |
| CPU to open 100 MB | 50 ms | 46 ms | 755 ms |

## Contributing

Every change starts with an issue; CI tests each pull request, merges it and tags a new
version. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
