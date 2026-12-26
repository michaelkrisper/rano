//! The terminal: raw mode, signals, decoding of input.

use crate::chars::decode;
use crate::text::memmem;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::{mem, ptr};

const ON: &[u8] = b"\x1b[?1049h\x1b[?7l\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[22;0t";
const OFF: &[u8] = b"\x1b[23;0t\x1b[?1006l\x1b[?1002l\x1b[?2004l\x1b[?7h\x1b[?25h\x1b[0m\x1b[?1049l";

pub static RESIZED: AtomicBool = AtomicBool::new(true);
static QUIT: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(s: libc::c_int) { if s == libc::SIGWINCH { RESIZED.store(true, Relaxed) } else { QUIT.store(s, Relaxed) } }

/// Raw mode while it lives.
pub struct Raw(libc::termios);

impl Raw {
    pub fn new() -> io::Result<Raw> {
        unsafe {
            let mut t: libc::termios = mem::zeroed();
            if libc::isatty(1) == 0 || libc::tcgetattr(0, &mut t) != 0 { return Err(io::Error::other("braucht ein Terminal")) }
            let mut sa: libc::sigaction = mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            for s in [libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP] { libc::sigaction(s, &sa, ptr::null_mut()); }
            let old = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(0, libc::TCSAFLUSH, &t);
            write(ON);
            Ok(Raw(old))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        write(OFF);
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &self.0) };
    }
}

/// One write without stdout's line buffer in between. Errors are ignored, a vanished
/// terminal shows up when reading.
pub fn write(b: &[u8]) {
    let mut o = mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(1) });
    let _ = o.write_all(b);
}

pub fn size() -> (usize, usize) {
    let mut w: libc::winsize = unsafe { mem::zeroed() };
    match unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut w) } {
        0 if w.ws_row > 0 && w.ws_col > 0 => (w.ws_row.into(), w.ws_col.into()),
        _ => (24, 80),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    None, Text(Vec<u8>), Paste(Vec<u8>), Mouse { b: u32, x: usize, y: usize, up: bool }, Ctrl(u8), Alt,
    Esc, Enter, Tab, BackTab, Backspace, Up, Down, Left, Right, Home, End, PageUp, PageDown, Delete, F1, F3,
}

#[derive(Clone, Debug)]
pub struct Press { pub key: Key, pub shift: bool, pub alt: bool, pub ctrl: bool }

impl From<Key> for Press { fn from(key: Key) -> Press { Press { key, shift: false, alt: false, ctrl: false } } }

/// The terminal went away or we were told to go.
pub struct Gone;

#[derive(Default)]
pub struct Input {
    buf: Vec<u8>,
    pos: usize,
    scanned: usize, // how far a missing terminator was looked for
}

impl Input {
    pub fn is_empty(&self) -> bool { self.pos == self.buf.len() }

    /// Waits up to ms (-1: forever) and appends what arrives. False: nothing did.
    pub fn fill(&mut self, ms: i32) -> Result<bool, Gone> {
        if self.is_empty() { self.buf.clear(); self.pos = 0 }
        loop {
            if QUIT.load(Relaxed) != 0 { return Err(Gone) }
            let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            match unsafe { libc::poll(&mut p, 1, ms) } {
                0 => return Ok(false),
                r if r < 0 => { if RESIZED.load(Relaxed) { return Ok(true) } continue }
                _ => {}
            }
            let old = self.buf.len();
            self.buf.reserve(16384);
            let n = unsafe { libc::read(0, self.buf.as_mut_ptr().add(old).cast(), self.buf.capacity() - old) };
            if n > 0 {
                unsafe { self.buf.set_len(old + n as usize) };
                return Ok(true);
            }
            if n == 0 || !matches!(io::Error::last_os_error().kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) { return Err(Gone) }
        }
    }

    /// Next key from the buffer, waiting only to complete a sequence.
    pub fn next(&mut self) -> Result<Press, Gone> {
        loop {
            if let Some(k) = self.parse() { self.scanned = 0; return Ok(k) }
            let had = self.buf.len();
            let esc = had - self.pos == 1 && self.buf[self.pos] == 0x1b;
            if self.fill(if esc { 30 } else { 1000 })? || self.buf.len() > had { continue }
            let rest = self.buf.split_off(self.pos);
            self.scanned = 0;
            return Ok(if esc { Key::Esc } else if let Some(t) = rest.strip_prefix(b"\x1b[200~") { Key::Paste(t.to_vec()) } else { Key::None }.into());
        }
    }

    fn take(&mut self, n: usize, k: Key) -> Option<Press> { self.pos += n; Some(k.into()) }

    fn parse(&mut self) -> Option<Press> {
        let p = &self.buf[self.pos..];
        let n = p.len();
        let c = *p.first()?;
        match c {
            0x1b => {}
            b'\r' | b'\n' => return self.take(1, Key::Enter),
            b'\t' => return self.take(1, Key::Tab),
            0x7f => return self.take(1, Key::Backspace),
            0..0x20 => return self.take(1, Key::Ctrl(c | 0x60)),
            _ => {
                // a run of text, up to the last complete character
                let mut i = 0;
                while i < n && p[i] >= 0x20 && p[i] != 0x7f {
                    let (c, l) = decode(&p[i..]);
                    if c.is_none() {
                        if i > 0 || (n < 4 && p[i] >= 0xc2) { break }
                        return self.take(1, Key::None); // not UTF-8, cannot come from a keyboard
                    }
                    i += l;
                }
                if i == 0 { return None }
                let t = p[..i].to_vec();
                return self.take(i, Key::Text(t));
            }
        }
        match p.get(1)? {
            b'O' => {
                let k = match p.get(2)? {
                    b'A' => Key::Up, b'B' => Key::Down, b'C' => Key::Right, b'D' => Key::Left,
                    b'H' => Key::Home, b'F' => Key::End, b'P' => Key::F1, b'R' => Key::F3, _ => Key::None,
                };
                self.take(3, k)
            }
            b']' | b'P' | b'_' | b'^' => {
                // a reply that came too late
                let from = self.scanned.max(2);
                match (from..n).find(|&i| p[i] == 7 || (p[i] == 0x1b && p.get(i + 1) == Some(&b'\\'))) {
                    Some(i) => { let l = i + if p[i] == 7 { 1 } else { 2 }; self.take(l, Key::None) }
                    None => { self.scanned = n - 1; None }
                }
            }
            b'[' => self.csi(),
            0x1b => self.take(1, Key::Esc),
            _ => self.take(2, Key::Alt),
        }
    }

    fn csi(&mut self) -> Option<Press> {
        let p = &self.buf[self.pos..];
        if *p.get(2)? == b'[' {
            // Linux console: F1 = ESC [ [ A
            let k = match p.get(3)? { b'A' => Key::F1, b'C' => Key::F3, _ => Key::None };
            return self.take(4, k);
        }
        let end = 2 + p[2..].iter().position(|c| (0x40..=0x7e).contains(c))?;
        let mut v = [0u32; 4];
        let mut k = 0;
        for &c in &p[2..end] {
            if c == b';' && k < 3 { k += 1 } else if c.is_ascii_digit() && v[k] < 100_000 { v[k] = v[k] * 10 + u32::from(c - b'0') }
        }
        let body = end + 1;
        if p[end] == b'~' && v[0] == 200 {
            let from = self.scanned.max(body);
            let Some(e) = memmem(&p[from..], b"\x1b[201~") else {
                self.scanned = body.max(p.len().saturating_sub(5));
                return None;
            };
            let t = p[body..from + e].to_vec();
            return self.take(from + e + 6, Key::Paste(t));
        }
        let key = match (p[end], v[0]) {
            (f @ (b'M' | b'm'), b) if p[2] == b'<' => Key::Mouse { b, x: v[1] as usize, y: v[2] as usize, up: f == b'm' },
            (b'A', _) => Key::Up, (b'B', _) => Key::Down, (b'C', _) => Key::Right, (b'D', _) => Key::Left,
            (b'H', _) | (b'~', 1 | 7) => Key::Home, (b'F', _) | (b'~', 4 | 8) => Key::End,
            (b'Z', _) => Key::BackTab, (b'~', 3) => Key::Delete, (b'~', 5) => Key::PageUp, (b'~', 6) => Key::PageDown,
            (b'P', _) | (b'~', 11) => Key::F1, (b'R', _) | (b'~', 13) => Key::F3,
            _ => Key::None,
        };
        let m = if matches!(key, Key::Mouse { .. } | Key::BackTab) { 0 } else { v[1].saturating_sub(1) };
        self.pos += body;
        Some(Press { key, shift: m & 1 != 0, alt: m & 2 != 0, ctrl: m & 4 != 0 })
    }

    /// Waits for the terminal's answer to an OSC 52 query and cuts it out of the
    /// input; keys around it stay queued. None: no answer in time.
    pub fn clipboard(&mut self, ms: u64) -> Result<Option<Vec<u8>>, Gone> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut from = self.pos;
        let mut found = None;
        loop {
            if found.is_none() {
                match memmem(&self.buf[from..], b"\x1b]52;") {
                    Some(i) => { found = Some(from + i); from += i + 5 }
                    None => from = from.max(self.buf.len().saturating_sub(4)),
                }
            }
            if let Some(a) = found {
                from += self.buf[from..].iter().position(|&c| c == 7 || c == 0x1b).unwrap_or(self.buf.len() - from);
                let end = match self.buf.get(from) { Some(7) => from + 1, Some(_) => from + 2, None => usize::MAX };
                if end <= self.buf.len() {
                    let body = &self.buf[a + 5..from];
                    let data = body.iter().position(|&c| c == b';').map_or(Vec::new(), |i| unbase64(&body[i + 1..]));
                    self.buf.drain(a..end);
                    return Ok(Some(data));
                }
            }
            let left = until.saturating_duration_since(std::time::Instant::now()).as_millis() as i32;
            // fill() would drop consumed bytes and shift the offsets
            if self.is_empty() { self.buf.clear(); self.pos = 0; from = 0 }
            if left == 0 || !self.fill(left)? { return Ok(None) }
        }
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64(s: &[u8], o: &mut Vec<u8>) {
    for c in s.chunks(3) {
        let v = u32::from(c[0]) << 16 | u32::from(*c.get(1).unwrap_or(&0)) << 8 | u32::from(*c.get(2).unwrap_or(&0));
        let d = |sh: u32| B64[(v >> sh & 63) as usize];
        o.extend([d(18), d(12), if c.len() > 1 { d(6) } else { b'=' }, if c.len() > 2 { d(0) } else { b'=' }]);
    }
}

fn unbase64(s: &[u8]) -> Vec<u8> {
    let (mut o, mut v, mut bits) = (Vec::with_capacity(s.len() / 4 * 3), 0u32, 0);
    for &c in s {
        let x = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => continue };
        v = v << 6 | u32::from(x);
        bits += 6;
        if bits >= 8 { bits -= 8; o.push((v >> bits) as u8) }
    }
    o
}
