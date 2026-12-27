//! rano: a small console editor with the usual keys (^S ^C ^V ^Z ^F, mouse). Rust
//! twin of cano, same behaviour, same tests.
//!
//! Screen: each row is built in memory and sent only if its hash changed.
//!
//! Clipboard: OSC 52 in both directions, so the terminal does the work. No helper
//! process, and it also works under sudo and over ssh.

mod chars;
mod hl;
mod term;
#[cfg(test)]
mod tests;
mod text;

use chars::{advance, cluster, columns, is_space, is_word, put_safe, TAB};
use hl::Hl;
use std::ffi::{CString, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;
use term::{Gone, Input, Key, Press};
use text::{memchr, memmem, Text, Undo};

/// Larger files stay uncoloured.
const HLFILE: usize = 64 << 20;
const GAP: usize = 65536;
/// All of them are always shown. If the line is short, the last labels go first.
const KEYS: [(&str, &str); 9] = [
    (" ^S", " Speichern"), (" ^Q", " Beenden"), (" ^F", " Suchen"), (" ^Z", " Zurück"), (" ^Y", " Vor"),
    (" ^A", " Alles"), (" ^X", " Ausschneiden"), (" ^C", " Kopieren"), (" ^V", " Einfügen"),
];

/// What the last edit was. Runs of the same kind share an undo step.
#[derive(Clone, Copy, PartialEq)]
enum Kind { Other, Type, Back, Forward }

/// Does the terminal answer clipboard queries?
#[derive(Clone, Copy, PartialEq)]
enum Osc { Maybe, Yes, No }

struct Prompt { label: &'static str, text: Vec<u8> }

#[derive(Default)]
struct Mouse { last: Option<(Instant, usize)>, clicks: u32, down: bool }

/// What the screen shows, to find out which rows can stay.
#[derive(Default)]
struct Screen {
    rows: usize,
    cols: usize,
    gutter: usize,
    top: usize,
    left: usize,
    hash: Vec<u64>,
    state: Vec<u8>, // highlighter state each row was drawn with
    drawn: Option<(usize, usize, usize)>, // top, left, gutter; None: with a selection
    cur_line: usize,
}

struct Editor {
    text: Text,
    undo: Undo,
    hl: Option<Hl>,
    cur: usize,
    anchor: Option<usize>, // selection lies between it and the cursor
    want: Option<usize>,   // column that up/down aim for
    last: (Kind, usize),
    name: Option<PathBuf>,
    disk: Option<Metadata>, // the file as read or written, None: new
    crlf: bool,
    tabs: bool,
    indent: usize,
    msg: String,
    prompt: Option<Prompt>,
    input: Input,
    screen: Screen,
    follow: bool, // bring the cursor into view on the next draw
    mouse: Mouse,
    clip: Vec<u8>,
    clip_line: bool, // whole line, pasted above the current one
    osc: Osc,
    query: Vec<u8>,
}

type Res<T> = Result<T, Gone>;

fn read_file(path: &Path) -> io::Result<Option<(Vec<u8>, Metadata)>> {
    let mut f = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        f => f?,
    };
    let m = f.metadata()?;
    if m.is_dir() { return Err(io::Error::other("ist ein Verzeichnis")) }
    let big = || io::Error::other("Datei zu groß (max. 4 GB)");
    if m.len() > text::MAX as u64 { return Err(big()) }
    let mut buf = Vec::with_capacity(GAP + m.len() as usize + 4096);
    buf.resize(GAP, 0);
    f.read_to_end(&mut buf)?;
    if buf.len() - GAP > text::MAX { return Err(big()) }
    Ok(Some((buf, m)))
}

// ---- file -----------------------------------------------------------------

impl Editor {
    fn open(name: Option<PathBuf>) -> io::Result<Editor> {
        let (mut buf, disk) = match name.as_deref().map(read_file).transpose()?.flatten() {
            Some((b, m)) => (b, Some(m)),
            None => (vec![0; GAP], None),
        };
        // CRLF is hidden while editing, but only if really every line has it.
        let mut crlf = false;
        let first = memchr(b'\n', &buf[GAP..]).map_or(0, |i| GAP + i);
        if first > GAP && buf[first - 1] == b'\r' {
            let (mut a, mut all) = (GAP, true);
            while let Some(i) = memchr(b'\n', &buf[a..]) {
                all &= i > 0 && buf[a + i - 1] == b'\r';
                a += i + 1;
            }
            if all {
                crlf = true;
                let mut w = GAP;
                for r in GAP..buf.len() {
                    if buf[r] != b'\r' || buf.get(r + 1) != Some(&b'\n') { buf[w] = buf[r]; w += 1 }
                }
                buf.truncate(w);
            }
        }
        let binary = memchr(0, &buf[GAP..buf.len().min(GAP + 8192)]).is_some();
        let mut e = Editor {
            text: Text::new(buf, GAP), undo: Undo::new(), hl: None, cur: 0, anchor: None, want: None, last: (Kind::Other, 0),
            name, disk, crlf, tabs: false, indent: 4, msg: String::new(), prompt: None, input: Input::default(),
            screen: Screen::default(), follow: true, mouse: Mouse::default(), clip: Vec::new(), clip_line: false,
            osc: Osc::Maybe, query: Vec::new(),
        };
        e.pick_language();
        e.guess_indent();
        if binary { e.say("Binärdatei") }
        else if let Some(n) = &e.name {
            if e.disk.is_none() { e.say("Neue Datei") } else if !writable(n) { e.say("Schreibgeschützt") }
        }
        Ok(e)
    }

    fn say(&mut self, s: impl Into<String>) { self.msg = s.into() }

    fn pick_language(&mut self) {
        let path = self.name.as_ref().map_or(&b""[..], |n| n.as_os_str().as_bytes());
        self.hl = if self.text.len() > HLFILE { None } else { Hl::pick(path, &self.text.line(0)) };
        self.text.known = 0;
        self.text.dirty = (0, usize::MAX);
    }

    fn guess_indent(&mut self) {
        let (mut tabs, mut spaces, mut min) = (0, 0, 8);
        for l in 0..self.text.lines().min(2000) {
            let s = self.text.line(l);
            let k = s.iter().take(9).take_while(|&&c| c == b' ').count();
            if s.first() == Some(&b'\t') { tabs += 1 }
            if (2..=8).contains(&k) && k.is_multiple_of(2) && k < s.len() { spaces += 1; min = min.min(k) }
        }
        self.tabs = tabs > spaces || (tabs + spaces == 0 && self.hl.as_ref().is_some_and(Hl::wants_tabs));
        if spaces > 0 { self.indent = min }
    }

    fn write_out(&self, f: &mut File) -> io::Result<()> {
        if !self.crlf { return self.text.write_to(f) }
        let mut w = io::BufWriter::with_capacity(65536, f);
        for l in 0..self.text.lines() {
            if l > 0 { w.write_all(b"\r\n")? }
            w.write_all(&self.text.line(l))?;
        }
        w.flush()
    }

    /// Writes next to the file and renames, so a crash or a full disk cannot leave
    /// half a file. False: not possible here (hard link, ACL, foreign owner, mount
    /// point).
    fn save_rename(&self, path: &Path, m: &Metadata) -> io::Result<bool> {
        let c = CString::new(path.as_os_str().as_bytes())?;
        let attrs = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
        let (Some(dir), Some(base)) = (path.parent(), path.file_name()) else { return Ok(false) };
        if !m.is_file() || m.nlink() > 1 || attrs > 0 { return Ok(false) }
        let mut tmp = OsString::from(".");
        tmp.push(base);
        tmp.push(format!(".{}", std::process::id()));
        let tmp = dir.join(tmp);
        let Ok(mut f) = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) else { return Ok(false) };
        let own = f.metadata()?;
        let same = (own.uid(), own.gid()) == (m.uid(), m.gid());
        let ready = (same || fchown(&f, Some(m.uid()), Some(m.gid())).is_ok())
            && f.set_permissions(fs::Permissions::from_mode(m.mode() & 0o7777)).is_ok();
        let r = if !ready { Ok(false) } else { self.write_out(&mut f).and_then(|_| f.sync_all()).map(|_| fs::rename(&tmp, path).is_ok()) };
        if !matches!(r, Ok(true)) { let _ = fs::remove_file(&tmp); }
        r
    }

    fn save_in_place(&mut self, path: &Path) -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
        self.text.all(); // sysfs wants everything in one write
        self.write_out(&mut f)?;
        if !f.metadata()?.is_file() { return Ok(()) }
        let end = f.stream_position()?;
        f.set_len(end)?;
        match unsafe { libc::fsync(f.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()).or_else(|e| if e.raw_os_error() == Some(libc::EINVAL) { Ok(()) } else { Err(e) }),
        }
    }

    fn save(&mut self) -> Res<bool> {
        if self.name.is_none() {
            let Some(s) = self.ask_text("Speichern als: ")?.filter(|s| !s.is_empty()) else { return Ok(false) };
            let p = PathBuf::from(OsString::from_vec(s));
            if p.exists() && !self.ask("Datei existiert schon. Überschreiben? (j/n)")?.unwrap_or(false) { return Ok(false) }
            self.name = Some(p);
            self.pick_language();
        }
        let name = self.name.clone().unwrap_or_default();
        let there = fs::metadata(&name).ok().zip(fs::canonicalize(&name).ok());
        if let (Some((m, _)), Some(d)) = (&there, &self.disk) {
            if (m.mtime(), m.mtime_nsec(), m.len()) != (d.mtime(), d.mtime_nsec(), d.len()) {
                if !self.ask("Datei wurde inzwischen von außen geändert. Überschreiben? (j/n)")?.unwrap_or(false) { return Ok(false) }
            } else if !self.undo.modified() {
                self.say("Keine Änderungen");
                return Ok(true);
            }
        }
        let n = self.text.len();
        if self.disk.is_none() && n > 0 && self.text.at(n - 1) != b'\n' {
            self.step(Kind::Other);
            self.change(n, 0, b"\n");
        }
        let r = match &there {
            Some((_, p)) if !writable(p) => Err(io::Error::last_os_error()),
            Some((m, p)) => self.save_rename(p, m).and_then(|done| if done { Ok(()) } else { self.save_in_place(p) }),
            None => self.save_in_place(&name),
        };
        if let Err(e) = r {
            let e = e.to_string();
            self.say(format!("Nicht gespeichert: {}", e.split(" (os error").next().unwrap_or(&e)));
            return Ok(false);
        }
        self.disk = fs::metadata(&name).ok();
        self.undo.mark_saved();
        self.last.0 = Kind::Other;
        let n = self.text.len();
        let tail = n > 0 && self.text.at(n - 1) == b'\n';
        self.say(format!("Gespeichert, {} Zeilen", self.text.lines() - usize::from(tail)));
        Ok(true)
    }

    /// Last resort when the terminal goes away or something crashes: unsaved text
    /// goes to <name>.rano-save.
    fn rescue(&self) {
        if !self.undo.modified() { return }
        let base = self.name.clone().unwrap_or("unbenannt".into()).into_os_string();
        for i in 0..10 {
            let mut p = base.clone();
            p.push(".rano-save");
            if i > 0 { p.push(i.to_string()) }
            if let Ok(mut f) = OpenOptions::new().write(true).create_new(true).mode(0o600).open(p) {
                let _ = self.text.write_to(&mut f);
                return;
            }
        }
    }
}

fn writable(p: &Path) -> bool {
    CString::new(p.as_os_str().as_bytes()).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0)
}

// ---- editing --------------------------------------------------------------

impl Editor {
    fn selection(&self) -> Option<(usize, usize)> {
        self.anchor.filter(|&a| a != self.cur).map(|a| (a.min(self.cur), a.max(self.cur)))
    }

    fn step(&mut self, kind: Kind) {
        if kind == Kind::Other || self.last != (kind, self.cur) { self.undo.group += 1 }
        self.last.0 = kind;
    }

    fn change(&mut self, p: usize, n: usize, s: &[u8]) { self.undo.change(&mut self.text, p, n, s, self.cur) }

    fn replace(&mut self, a: usize, b: usize, s: &[u8], kind: Kind) {
        self.step(kind);
        self.change(a, b - a, s);
        self.jump(a + s.len());
        self.last.1 = self.cur;
    }

    fn jump(&mut self, p: usize) {
        self.cur = p;
        self.anchor = None;
        self.want = None;
    }

    fn fits(&mut self, n: usize) -> bool {
        let ok = self.text.len() + n <= text::MAX;
        if !ok { self.say("Datei zu groß (max. 4 GB)") }
        ok
    }

    fn put(&mut self, s: &[u8], kind: Kind) {
        if s.is_empty() || !self.fits(s.len()) { return }
        let sel = self.selection();
        // undo word by word
        let word = kind == Kind::Type && self.cur > 0 && is_space(self.text.at(self.cur - 1)) && !is_space(s[0]);
        if sel.is_some() || word { self.last.0 = Kind::Other }
        let (a, b) = sel.unwrap_or((self.cur, self.cur));
        self.replace(a, b, s, kind);
    }

    fn rub(&mut self, a: usize, b: usize, kind: Kind) {
        let (a, b, kind) = self.selection().map_or((a, b, kind), |(a, b)| (a, b, Kind::Other));
        if a != b { self.replace(a, b, b"", kind) }
    }

    fn undo_redo(&mut self, undo: bool) {
        let r = if undo { self.undo.undo(&mut self.text) } else { self.undo.redo(&mut self.text) };
        match r {
            Some(c) => { self.jump(c); self.last.0 = Kind::Other }
            None => self.say(if undo { "Nichts mehr rückgängig zu machen" } else { "Nichts zu wiederholen" }),
        }
    }

    fn column(&self, l: usize, p: usize) -> usize {
        let (s, n) = (self.text.line(l), p - self.text.start(l));
        let (mut i, mut col) = (0, 0);
        while i < n { (i, col) = advance(&s, i, col) }
        col
    }

    fn at_column(&self, l: usize, want: usize) -> usize {
        let s = self.text.line(l);
        let (mut i, mut col) = (0, 0);
        while i < s.len() {
            let (j, c) = advance(&s, i, col);
            if c > want { break }
            (i, col) = (j, c);
        }
        self.text.start(l) + i
    }

    fn next_char(&self, p: usize) -> usize {
        let e = self.text.end(self.text.line_of(p));
        if p >= e { return (p + 1).min(self.text.len()) }
        p + advance(&self.text.slice(p, e), 0, 0).0
    }

    fn prev_char(&self, p: usize) -> usize {
        let a = self.text.start(self.text.line_of(p));
        if p == a { return p.saturating_sub(1) }
        let mut q = p - 1;
        while q > a && p - q < 128 && self.text.at(q) >= 0x80 { q -= 1 }
        let s = self.text.slice(q, p);
        let mut i = 0;
        loop {
            let j = advance(&s, i, 0).0;
            if j >= s.len() { return q + i }
            i = j;
        }
    }

    fn word_right(&self, mut p: usize) -> usize {
        let (t, n) = (&self.text, self.text.len());
        let word = p < n && is_word(t.at(p));
        while p < n && is_word(t.at(p)) == word && !is_space(t.at(p)) { p += 1 }
        while p < n && is_space(t.at(p)) { p += 1 }
        p
    }

    fn word_left(&self, mut p: usize) -> usize {
        let t = &self.text;
        while p > 0 && is_space(t.at(p - 1)) { p -= 1 }
        let word = p > 0 && is_word(t.at(p - 1));
        while p > 0 && is_word(t.at(p - 1)) == word && !is_space(t.at(p - 1)) { p -= 1 }
        p
    }

    /// Moves the cursor; with shift the selection grows along.
    fn go(&mut self, p: usize, shift: bool) {
        let a = shift.then(|| self.anchor.unwrap_or(self.cur));
        self.jump(p);
        self.anchor = a;
    }

    fn vertical(&mut self, d: isize, shift: bool) {
        let l = self.text.line_of(self.cur);
        let want = self.want.unwrap_or_else(|| self.column(l, self.cur));
        let p = match l.checked_add_signed(d) {
            None => 0,
            Some(t) if t >= self.text.lines() => self.text.len(),
            Some(t) => self.at_column(t, want),
        };
        self.go(p, shift);
        self.want = Some(want);
    }

    fn newline(&mut self) {
        let a = self.selection().map_or(self.cur, |s| s.0);
        let mut s = vec![b'\n'];
        s.extend(self.text.slice(self.text.start(self.text.line_of(a)), a).iter().take_while(|c| matches!(c, b' ' | b'\t')));
        self.put(&s, Kind::Type);
    }

    fn shift_lines(&mut self, out: bool) {
        let sel = self.selection();
        let (a, b) = sel.unwrap_or((self.cur, self.cur));
        let (first, mut last) = (self.text.line_of(a), self.text.line_of(b));
        if last > first && self.text.start(last) == b { last -= 1 }
        self.step(Kind::Other);
        let mut k = 0;
        for l in first..=last {
            let p = self.text.start(l);
            if out {
                let s = self.text.line(l);
                k = if s.first() == Some(&b'\t') { 1 } else { s.iter().take(self.indent).take_while(|&&c| c == b' ').count() };
                self.change(p, k, b"");
            } else if self.text.end(l) > p {
                self.change(p, 0, if self.tabs { b"\t" } else { &b"        "[..self.indent] });
            }
        }
        let p = self.text.start(first);
        if sel.is_some() {
            self.jump(self.text.below(last));
            self.anchor = Some(p);
        } else {
            self.jump(p.max(self.cur.saturating_sub(k)));
        }
    }

    fn tab(&mut self) {
        let (a, b) = self.selection().unwrap_or((self.cur, self.cur));
        let l = self.text.line_of(a);
        if l != self.text.line_of(b) { return self.shift_lines(false) }
        let w = self.indent - self.column(l, a) % self.indent;
        self.put(if self.tabs { b"\t" } else { &b"        "[..w] }, Kind::Type);
    }

    fn backspace(&mut self) {
        let a = self.text.start(self.text.line_of(self.cur));
        let k = self.cur - a;
        let blank = !self.tabs && k > 0 && k.is_multiple_of(self.indent) && self.text.slice(a, self.cur).iter().all(|&c| c == b' ');
        self.rub(if blank { self.cur - self.indent } else { self.prev_char(self.cur) }, self.cur, Kind::Back);
    }

    fn copy(&mut self, cut: bool) {
        let sel = self.selection();
        self.clip_line = sel.is_none();
        let (a, b) = sel.unwrap_or_else(|| {
            let l = self.text.line_of(self.cur);
            (self.text.start(l), self.text.below(l))
        });
        if a == b { return }
        self.clip = self.text.slice(a, b).into_owned();
        if self.clip.len() > 32 << 20 {
            self.say("Zu groß für die Zwischenablage, nur hier im Editor kopiert");
            self.osc = Osc::No;
        } else {
            let mut o = b"\x1b]52;c;".to_vec();
            term::base64(&self.clip, &mut o);
            o.extend(b"\x1b\\");
            term::write(&o);
        }
        if cut { self.replace(a, b, b"", Kind::Other) }
    }

    fn paste(&mut self) -> Res<()> {
        if self.osc != Osc::No {
            term::write(b"\x1b]52;c;?\x1b\\");
            match self.input.clipboard(if self.osc == Osc::Yes { 2000 } else { 500 })? {
                Some(got) => {
                    self.osc = Osc::Yes;
                    let got = fix_newlines(got);
                    if !got.is_empty() && got != self.clip { self.clip = got; self.clip_line = false }
                }
                None if self.osc == Osc::Maybe => self.osc = Osc::No,
                None => {}
            }
        }
        let clip = std::mem::take(&mut self.clip);
        if self.clip_line && self.selection().is_none() {
            if self.fits(clip.len()) {
                self.step(Kind::Other);
                self.change(self.text.start(self.text.line_of(self.cur)), 0, &clip);
                self.jump(self.cur + clip.len());
            }
        } else {
            self.put(&clip, Kind::Other);
        }
        self.clip = clip;
        Ok(())
    }
}

fn fix_newlines(mut s: Vec<u8>) -> Vec<u8> {
    if memchr(b'\r', &s).is_none() { return s }
    let mut w = 0;
    for i in 0..s.len() {
        if s[i] == b'\n' && i > 0 && s[i - 1] == b'\r' { continue }
        s[w] = s[i];
        w += 1;
    }
    s.truncate(w);
    s.iter_mut().filter(|c| **c == b'\r').for_each(|c| *c = b'\n');
    s
}

// ---- search ---------------------------------------------------------------

fn is_upper(s: &[u8], i: usize) -> bool {
    s[i].is_ascii_uppercase() || (i > 0 && s[i - 1] == 0xc3 && matches!(s[i], 0x80..=0x9e) && s[i] != 0x97)
}

/// t starts with q, which is lower case.
fn starts_folded(t: &[u8], q: &[u8]) -> bool {
    t.len() >= q.len() && (0..q.len()).all(|i| t[i] == q[i] || (is_upper(t, i) && t[i] | 0x20 == q[i]))
}

/// Case matters only if the query contains a capital. Wraps around.
fn find_next(t: &[u8], q: &[u8], from: usize) -> Option<usize> {
    if q.is_empty() || q.len() > t.len() { return None }
    let fold = !(0..q.len()).any(|i| is_upper(q, i));
    let search = |a: usize, b: usize| {
        if !fold { return memmem(&t[a..b], q).map(|i| a + i) }
        let (lo, up) = (q[0], q[0].to_ascii_uppercase());
        (a..(b + 1).saturating_sub(q.len())).find(|&i| (t[i] == lo || t[i] == up) && starts_folded(&t[i..], q))
    };
    search(from, t.len()).or_else(|| search(0, (from + q.len()).min(t.len())))
}

/// Last hit in front of from, wraps around.
fn find_prev(t: &[u8], q: &[u8], from: usize) -> Option<usize> {
    if q.is_empty() || q.len() > t.len() { return None }
    let fold = !(0..q.len()).any(|i| is_upper(q, i));
    let last = t.len() - q.len();
    let hit = |&i: &usize| if fold { starts_folded(&t[i..], q) } else { t[i..].starts_with(q) };
    (0..from.min(last + 1)).rev().find(hit).or_else(|| (from.min(last + 1)..=last).rev().find(hit))
}

impl Editor {
    fn hit(&mut self, p: Option<usize>) -> bool {
        match p {
            Some(p) => { self.jump(p + self.query.len()); self.anchor = Some(p) }
            None => self.say("Nicht gefunden"),
        }
        p.is_some()
    }

    fn search_on(&mut self, back: bool, from: usize) -> bool {
        let t = self.text.all();
        let p = if back { find_prev(t, &self.query, from) } else { find_next(t, &self.query, from) };
        self.hit(p)
    }

    fn search(&mut self) -> Res<()> {
        let before = (self.cur, self.anchor);
        let sel = self.selection();
        let start = sel.map_or(self.cur, |s| s.0);
        let mut there = false; // the selection is a hit
        if let Some((a, b)) = sel {
            if b - a == self.query.len() && find_next(self.text.all(), &self.query, a) == Some(a) {
                there = self.search_on(false, b); // ^F on a hit: the next one
            } else if b - a < 200 && memchr(b'\n', &self.text.slice(a, b)).is_none() {
                self.query = self.text.slice(a, b).into_owned();
                there = self.hit(Some(a));
            }
        }
        self.prompt = Some(Prompt { label: "Suchen: ", text: self.query.clone() });
        self.say("^F Weiter  ↑ Zurück  Enter Fertig  Esc Abbrechen");
        let mut fresh = true;
        loop {
            let k = self.key()?;
            self.msg.clear();
            match k.key {
                Key::Enter => {
                    if fresh && !there { self.search_on(false, start); }
                    break;
                }
                Key::Esc | Key::Ctrl(b'q' | b'c') => { (self.cur, self.anchor) = before; break }
                Key::Down | Key::Ctrl(b'f') => { self.search_on(false, if fresh && !there { start } else { self.cur }); }
                Key::Up => { self.search_on(true, self.anchor.unwrap_or(self.cur)); }
                key => {
                    let Some(p) = &mut self.prompt else { break };
                    if fresh && matches!(key, Key::Text(_) | Key::Paste(_) | Key::Backspace) { p.text.clear() }
                    if key == Key::Backspace && fresh { fresh = false; self.query.clear(); continue }
                    if !edit_prompt(&mut p.text, &key) { continue }
                    self.query = p.text.clone();
                    if self.query.is_empty() || !self.search_on(false, start) { self.jump(start) }
                }
            }
            fresh = false;
            self.follow = true;
        }
        self.prompt = None;
        Ok(())
    }
}

// ---- prompts --------------------------------------------------------------

/// True: the text changed.
fn edit_prompt(s: &mut Vec<u8>, k: &Key) -> bool {
    match k {
        Key::Text(t) | Key::Paste(t) => {
            let n = t.iter().take_while(|&&c| c >= 0x20).count();
            s.extend(&t[..n]);
            n > 0
        }
        Key::Backspace if !s.is_empty() => {
            while s.pop().is_some_and(|c| c & 0xc0 == 0x80) {}
            true
        }
        Key::Ctrl(b'h') if !s.is_empty() => { s.clear(); true }
        _ => false,
    }
}

impl Editor {
    fn ask_text(&mut self, label: &'static str) -> Res<Option<Vec<u8>>> {
        self.prompt = Some(Prompt { label, text: Vec::new() });
        self.msg.clear();
        loop {
            let k = self.key()?.key;
            match k {
                Key::Esc | Key::Ctrl(b'q' | b'c') => { self.prompt = None; return Ok(None) }
                Key::Enter => return Ok(self.prompt.take().map(|p| p.text)),
                _ => if let Some(p) = &mut self.prompt { edit_prompt(&mut p.text, &k); }
            }
        }
    }

    /// Yes, no, or None for escape.
    fn ask(&mut self, label: &'static str) -> Res<Option<bool>> {
        self.prompt = Some(Prompt { label, text: Vec::new() });
        self.msg.clear();
        let r = loop {
            match self.key()?.key {
                Key::Esc | Key::Ctrl(b'q' | b'c') => break None,
                Key::Text(t) => match t[0] | 32 { b'j' | b'y' => break Some(true), b'n' => break Some(false), _ => {} },
                _ => {}
            }
        };
        self.prompt = None;
        Ok(r)
    }

    /// Next key. Draws whenever there is nothing left to process.
    fn key(&mut self) -> Res<Press> {
        while self.input.is_empty() {
            if term::RESIZED.load(Relaxed) || !self.input.fill(0)? { self.draw() }
            if self.input.is_empty() { self.input.fill(-1)?; }
        }
        self.input.next()
    }
}

// ---- drawing --------------------------------------------------------------

const SELECTED: u8 = 100;
const ODD: u8 = 101;

fn set_attr(o: &mut Vec<u8>, a: u8) {
    o.extend(b"\x1b[0;");
    o.extend(match a { SELECTED => "7", ODD => "31;7", a => hl::SGR[a as usize] }.bytes());
    o.push(b'm');
}

impl Screen {
    fn flush(&mut self, r: usize, row: &mut Vec<u8>, out: &mut Vec<u8>) {
        let h = row.iter().fold(0xcbf29ce484222325u64, |h, &c| (h ^ u64::from(c)).wrapping_mul(0x100000001b3));
        if self.hash[r] != h {
            self.hash[r] = h;
            let _ = write!(out, "\x1b[{};1H\x1b[0m\x1b[2K", r + 1);
            out.extend_from_slice(row);
        }
        row.clear();
    }
}

impl Editor {
    fn draw(&mut self) {
        let mut out = Vec::with_capacity(4096);
        if term::RESIZED.swap(false, Relaxed) {
            let (h, w) = term::size();
            let rows = (h - 1).max(1);
            self.screen = Screen { rows, cols: w, hash: vec![0; rows + 1], state: vec![0; rows], drawn: None, ..std::mem::take(&mut self.screen) };
            out.extend(b"\x1b[2J");
        }
        let n = self.text.lines();
        let cl = self.text.line_of(self.cur);
        let cc = self.column(cl, self.cur);
        let sc = &mut self.screen;
        sc.gutter = if sc.cols < 30 { 0 } else { n.ilog10().max(2) as usize + 2 };
        let (width, rows) = (sc.cols - sc.gutter, sc.rows);
        if self.follow {
            if cl < sc.top || cl >= sc.top + rows {
                let near = cl + 2 >= sc.top && cl < sc.top + rows + 2;
                sc.top = if !near { cl.saturating_sub(rows / 2) } else if cl < sc.top { cl } else { cl + 1 - rows };
            }
            if cc < sc.left { sc.left = cc.saturating_sub(width / 4) }
            if cc >= sc.left + width { sc.left = cc + 1 + width / 4 - width }
            if cc < width { sc.left = 0 }
        }
        sc.top = sc.top.min(n - 1);
        let (top, left, gutter) = (sc.top, sc.left, sc.gutter);
        let sel = self.selection();
        let same = sel.is_none() && self.screen.drawn == Some((top, left, gutter));
        out.extend(b"\x1b[?2026h\x1b[?25l");
        let mut row = Vec::with_capacity(1024);
        let mut colors = Vec::new();
        for r in 0..rows {
            let l = top + r;
            let st = if l < n { self.state_at(l) } else { 0 };
            let clean = l < self.text.dirty.0 || l > self.text.dirty.1;
            if same && clean && l != cl && l != self.screen.cur_line && self.screen.state[r] == st { continue }
            self.screen.state[r] = st;
            if l < n { self.draw_line(l, l == cl, sel.unwrap_or((0, 0)), st, &mut colors, &mut row) }
            self.screen.flush(r, &mut row, &mut out);
        }
        self.screen.drawn = sel.is_none().then_some((top, left, gutter));
        self.screen.cur_line = cl;
        self.text.dirty = (usize::MAX, 0);
        let prompt_x = self.draw_status(cl, &mut row);
        self.screen.flush(rows, &mut row, &mut out);
        let _ = if self.prompt.is_some() {
            write!(out, "\x1b[0m\x1b[{};{}H\x1b[?25h", rows + 1, prompt_x)
        } else if (top..top + rows).contains(&cl) && (left..left + width).contains(&cc) {
            write!(out, "\x1b[0m\x1b[{};{}H\x1b[?25h", cl - top + 1, gutter + cc - left + 1)
        } else {
            Ok(())
        };
        out.extend(b"\x1b[?2026l");
        term::write(&out);
    }

    /// Highlighter state at the start of line l.
    fn state_at(&mut self, l: usize) -> u8 {
        let Some(hl) = &self.hl else { return 0 };
        for k in self.text.known..l {
            let s = hl.line(&self.text.line(k), self.text.state(k), None);
            self.text.set_state(k + 1, s);
        }
        self.text.known = self.text.known.max(l);
        self.text.state(l)
    }

    fn draw_line(&mut self, l: usize, here: bool, sel: (usize, usize), st: u8, colors: &mut Vec<u8>, row: &mut Vec<u8>) {
        let Screen { gutter, left, cols, .. } = self.screen;
        if gutter > 0 { let _ = write!(row, "\x1b[{}m{:>w$} \x1b[0m", if here { "0" } else { "38;5;240" }, l + 1, w = gutter - 1); }
        let a = self.text.start(l);
        let (sa, sb) = (sel.0.saturating_sub(a), sel.1.saturating_sub(a));
        let s = self.text.line(l);
        let n = s.len();
        let mut after = None;
        if colors.len() < n || self.hl.is_none() { colors.clear(); colors.resize(n, hl::DEF) }
        if let Some(hl) = &self.hl { after = Some(hl.line(&s, st, Some(&mut colors[..n]))) }
        let selected = |i: usize| i >= sa && i < sb;
        let end = left + cols - gutter;
        let (mut i, mut col, mut attr) = (0, 0, hl::DEF);
        while i < n && col < end {
            if col >= left {
                // the usual case: a run of ASCII in one colour
                let mut stop = n.min(i + end - col);
                if i < sa { stop = stop.min(sa) } else if i < sb { stop = stop.min(sb) }
                let mut j = i;
                while j < stop && (0x20..0x7f).contains(&s[j]) && s.get(j + 1).is_none_or(|&c| c < 0x80) && colors[j] == colors[i] { j += 1 }
                if j > i {
                    let now = if selected(i) { SELECTED } else { colors[i] };
                    if now != attr { attr = now; set_attr(row, now) }
                    row.extend_from_slice(&s[i..j]);
                    col += j - i;
                    i = j;
                    continue;
                }
            }
            let tab = s[i] == b'\t';
            let c = cluster(&s[i..]);
            let (j, w, odd) = if tab { (i + 1, TAB - col % TAB, false) } else { (i + c.len, c.width, c.odd) };
            if col + w > left {
                let now = if selected(i) { SELECTED } else if odd { ODD } else { colors[i] };
                if now != attr { attr = now; set_attr(row, now) }
                if tab || col < left || col + w > end {
                    row.resize(row.len() + (col + w).min(end) - col.max(left), b' ');
                } else if odd {
                    if w == 2 { row.extend([b'^', s[i] ^ 0x40]) } else { row.extend("\u{fffd}".bytes()) }
                } else {
                    row.extend_from_slice(&s[i..j]);
                    // Terminals disagree about long sequences: set the column ourselves.
                    if j - i > 3 { let _ = write!(row, "\x1b[{}G", gutter + col + w - left + 1); }
                }
            }
            i = j;
            col += w;
        }
        if i == n && selected(n) && (left..end).contains(&col) { row.extend(b"\x1b[0;7m ") }
        if let Some(st) = after {
            if self.text.known == l && l + 1 < self.text.lines() {
                self.text.set_state(l + 1, st);
                self.text.known += 1;
            }
        }
    }

    /// Returns the cursor column of the prompt.
    fn draw_status(&self, cl: usize, row: &mut Vec<u8>) -> usize {
        let width = self.screen.cols;
        let (mut w, x);
        row.extend(b"\x1b[0;7m");
        if let Some(p) = &self.prompt {
            w = put_safe(row, p.label.as_bytes(), width);
            let mut s = &p.text[..];
            while !s.is_empty() && w + columns(s) + 1 > width { s = &s[cluster(s).len..] }
            w += put_safe(row, s, width - w);
            x = w + 1;
            if !self.msg.is_empty() && w + columns(self.msg.as_bytes()) + 4 < width {
                row.extend(b"   ");
                w += 3 + put_safe(row, self.msg.as_bytes(), width);
            }
        } else {
            let mut name = self.name.as_ref().map_or(&b"[Neu]"[..], |n| n.as_os_str().as_bytes());
            if columns(name) > width / 3 { name = name.rsplit(|&c| c == b'/').next().unwrap_or(name) }
            let n = self.text.lines();
            let right = |l: usize| format!("^G Zeile {l}/{n} ");
            row.push(b' ');
            x = 0;
            w = 1 + put_safe(row, name, width.saturating_sub(4));
            let room = width.saturating_sub(w + right(n).len() + 3); // widest, so that the labels stay put
            if self.undo.modified() { row.extend(b" *"); w += 2 }
            let mut need = 2 + 3 * KEYS.len();
            if !self.msg.is_empty() {
                row.extend(b"   ");
                w += 3 + put_safe(row, self.msg.as_bytes(), width.saturating_sub(w + 3));
            } else if need <= room {
                let mut labels = true;
                row.extend(b"  ");
                for (key, label) in KEYS {
                    let l = label.chars().count();
                    row.extend(key.bytes());
                    labels &= need + l <= room;
                    if labels { row.extend(label.bytes()); need += l }
                }
                w += need;
            }
            let right = right(cl + 1);
            if w + right.len() < width {
                row.resize(row.len() + width - right.len() - w, b' ');
                row.extend(right.bytes());
                w = width;
            }
        }
        row.resize(row.len() + width.saturating_sub(w), b' ');
        x
    }
}

// ---- commands -------------------------------------------------------------

impl Editor {
    fn on_mouse(&mut self, b: u32, x: usize, y: usize, up: bool) {
        let n = self.text.lines();
        let Screen { rows, gutter, left, .. } = self.screen;
        if b & 64 != 0 {
            let top = &mut self.screen.top;
            *top = if b & 1 != 0 { (*top + 3).min(n - 1) } else { top.saturating_sub(3) };
            return;
        }
        if up { self.mouse.down = false; return }
        let drag = b & 32 != 0;
        if b & 3 != 0 || (!drag && y > rows) { return }
        let l = self.screen.top + y.saturating_sub(1);
        let p = if l < n { self.at_column(l, (x + left).saturating_sub(1 + gutter)) } else { self.text.len() };
        if drag {
            if !self.mouse.down { return }
            self.follow = true;
            if p != self.cur { self.go(p, true) }
            let top = &mut self.screen.top;
            if y >= rows && *top + 1 < n { *top += 1 } else if y <= 1 { *top = top.saturating_sub(1) }
            return;
        }
        let again = self.mouse.last.is_some_and(|(t, q)| q == p && t.elapsed().as_millis() < 400);
        self.mouse = Mouse { last: Some((Instant::now(), p)), clicks: if again { self.mouse.clicks % 3 + 1 } else { 1 }, down: true };
        self.jump(p);
        let (mut a, mut e) = (p, p);
        match self.mouse.clicks {
            2 => {
                while a > 0 && is_word(self.text.at(a - 1)) { a -= 1 }
                while e < self.text.len() && is_word(self.text.at(e)) { e += 1 }
            }
            3 => { let l = self.text.line_of(p); (a, e) = (self.text.start(l), self.text.below(l)) }
            _ => return,
        }
        (self.anchor, self.cur) = (Some(a), e);
    }

    fn goto_line(&mut self, l: usize) { self.jump(self.text.start(l.clamp(1, self.text.lines()) - 1)) }

    fn leave(&mut self) -> Res<bool> {
        if !self.undo.modified() { return Ok(true) }
        match self.ask("Änderungen speichern? (j)a  (n)ein  (Esc) zurück")? {
            Some(true) => self.save(),
            Some(false) => Ok(true),
            None => Ok(false),
        }
    }

    /// True: quit.
    fn handle(&mut self, p: Press) -> Res<bool> {
        let Press { key, shift, alt, ctrl } = p;
        if key == Key::None { return Ok(false) }
        self.msg.clear();
        self.follow = !matches!(key, Key::Mouse { .. });
        if alt { return Ok(false) }
        let page = self.screen.rows as isize - 1;
        let l = self.text.line_of(self.cur);
        match key {
            Key::None | Key::Alt => {}
            Key::Text(s) => self.put(&s, Kind::Type),
            Key::Paste(s) => self.put(&fix_newlines(s), Kind::Other),
            Key::Mouse { b, x, y, up } => self.on_mouse(b, x, y, up),
            Key::Esc => self.anchor = None,
            Key::Up => self.vertical(-1, shift),
            Key::Down => self.vertical(1, shift),
            Key::PageUp => { self.screen.top = self.screen.top.saturating_sub(page as usize); self.vertical(-page, shift) }
            Key::PageDown => {
                if self.screen.top + self.screen.rows < self.text.lines() { self.screen.top += page as usize }
                self.vertical(page, shift);
            }
            Key::Left | Key::Right => {
                let left = key == Key::Left;
                let p = match self.selection() {
                    Some((a, b)) if !shift => if left { a } else { b },
                    _ => match (left, ctrl) {
                        (true, true) => self.word_left(self.cur),
                        (true, false) => self.prev_char(self.cur),
                        (false, true) => self.word_right(self.cur),
                        (false, false) => self.next_char(self.cur),
                    },
                };
                self.go(p, shift);
            }
            Key::Home if ctrl => self.go(0, shift),
            Key::Home => {
                let a = self.text.start(l);
                let b = a + self.text.line(l).iter().take_while(|&&c| is_space(c)).count();
                self.go(if self.cur == b { a } else { b }, shift);
            }
            Key::End => self.go(if ctrl { self.text.len() } else { self.text.end(l) }, shift),
            Key::Delete => self.rub(self.cur, if ctrl { self.word_right(self.cur) } else { self.next_char(self.cur) }, Kind::Forward),
            Key::Backspace => self.backspace(),
            Key::Enter => self.newline(),
            Key::Tab => self.tab(),
            Key::BackTab => self.shift_lines(true),
            Key::Ctrl(c) => match c {
                b'h' => self.rub(self.word_left(self.cur), self.cur, Kind::Back),
                b's' => { self.save()?; }
                b'q' => return self.leave(),
                b'z' => self.undo_redo(true),
                b'y' => self.undo_redo(false),
                b'c' => self.copy(false),
                b'x' => self.copy(true),
                b'v' => self.paste()?,
                b'a' => { self.jump(self.text.len()); self.anchor = Some(0); self.follow = false }
                b'f' => self.search()?,
                b'g' => {
                    let s = self.ask_text("Zeile: ")?.unwrap_or_default();
                    if let Ok(l) = String::from_utf8_lossy(&s).trim().parse() { self.goto_line(l) }
                }
                _ => {}
            },
        }
        Ok(false)
    }

    fn run(&mut self) -> Res<()> {
        loop {
            let k = self.key()?;
            if self.handle(k)? { return Ok(()) }
        }
    }
}

fn main() {
    const USAGE: &str = "rano [+ZEILE] [DATEI | DATEI:ZEILE]";
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut line = None;
    if args.first().is_some_and(|a| a == "-h" || a == "--help") { return println!("{USAGE}") }
    if args.first().is_some_and(|a| a == "--version") { return println!("rano {}", env!("RANO_VERSION")) }
    if let Some(l) = args.first().and_then(|a| a.to_str()?.strip_prefix('+')?.parse().ok()) { line = Some(l); args.remove(0); }
    if args.first().is_some_and(|a| a == "--") { args.remove(0); }
    if args.len() > 1 { eprintln!("{USAGE}"); std::process::exit(2) }
    let mut name = args.pop().map(PathBuf::from);
    if let Some((f, l)) = name.as_ref().filter(|n| !n.exists()).and_then(|n| n.to_str()?.rsplit_once(':')) {
        if let (Ok(l), true) = (l.parse(), Path::new(f).exists()) { line = Some(l); name = Some(f.into()) }
    }
    let die = |what: &str, e: io::Error| -> ! {
        let e = e.to_string();
        eprintln!("rano: {what}: {}", e.split(" (os error").next().unwrap_or(&e));
        std::process::exit(1)
    };
    unsafe { libc::setlocale(libc::LC_CTYPE, c"C.UTF-8".as_ptr()) }; // wcwidth, whatever LANG says
    let shown = name.as_ref().map(|n| n.display().to_string()).unwrap_or_default();
    let mut e = Editor::open(name).unwrap_or_else(|e| die(&shown, e));
    let raw = term::Raw::new().unwrap_or_else(|e| die("Terminal", e));
    let mut title = b"\x1b]2;".to_vec();
    put_safe(&mut title, Path::new(&shown).file_name().map_or(b"rano", |n| n.as_bytes()), 200);
    title.extend(b"\x1b\\");
    term::write(&title);
    if let Some(l) = line { e.goto_line(l) }
    let r = catch_unwind(AssertUnwindSafe(|| e.run()));
    if !matches!(r, Ok(Ok(()))) { e.rescue() }
    drop(raw);
    if !matches!(r, Ok(Ok(()))) { std::process::exit(1) }
}
