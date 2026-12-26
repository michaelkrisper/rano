//! Text: one gap buffer holding the file's bytes. The line index is a gap array
//! that shares the text gap's position: starts in front of the gap are stored as
//! offsets from the beginning, starts behind it as distances from the end. Typing
//! therefore changes neither half, and only moving the gap costs anything.

use std::borrow::Cow;
use std::io::{self, Write};

/// Offsets are stored in 32 bits.
pub const MAX: usize = 0xfff0_0000;
const LGAP: usize = 1024;

pub fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    let p = unsafe { libc::memchr(s.as_ptr().cast(), c.into(), s.len()) };
    (!p.is_null()).then(|| p as usize - s.as_ptr() as usize)
}

pub fn memmem(s: &[u8], t: &[u8]) -> Option<usize> {
    let p = unsafe { libc::memmem(s.as_ptr().cast(), s.len(), t.as_ptr().cast(), t.len()) };
    (!p.is_null()).then(|| p as usize - s.as_ptr() as usize)
}

pub struct Text {
    buf: Vec<u8>, // text = [0,gs) + [ge,..)
    gs: usize,
    ge: usize,
    lo: Vec<u32>,
    st: Vec<u8>, // highlighter state at each line start
    lgs: usize,
    lge: usize,
    /// Last line whose highlighter state is known.
    pub known: usize,
    /// Lines changed since the last draw.
    pub dirty: (usize, usize),
}

impl Text {
    /// The first gap bytes of buf are filler, the text follows.
    pub fn new(buf: Vec<u8>, gap: usize) -> Text {
        let mut t = Text { buf, gs: 0, ge: gap, lo: Vec::new(), st: Vec::new(), lgs: 1, lge: LGAP, known: 0, dirty: (0, usize::MAX) };
        let n = t.len();
        t.lo.reserve(2 * LGAP + n / 32);
        t.lo.resize(LGAP, 0);
        let text = &t.buf[gap..];
        let mut p = 0;
        while let Some(i) = memchr(b'\n', &text[p..]) {
            p += i + 1;
            t.lo.push((n - p) as u32);
        }
        t.st = vec![0; t.lo.len()];
        t
    }

    pub fn len(&self) -> usize { self.buf.len() - (self.ge - self.gs) }
    pub fn lines(&self) -> usize { self.lo.len() - (self.lge - self.lgs) }
    pub fn at(&self, p: usize) -> u8 { self.buf[if p < self.gs { p } else { p + self.ge - self.gs }] }

    pub fn start(&self, l: usize) -> usize {
        if l < self.lgs { self.lo[l] as usize } else { self.len() - self.lo[l + self.lge - self.lgs] as usize }
    }

    /// End of the line without its newline.
    pub fn end(&self, l: usize) -> usize {
        if l + 1 < self.lines() { self.start(l + 1) - 1 } else { self.len() }
    }

    /// Start of the following line, or the end of the text.
    pub fn below(&self, l: usize) -> usize { if l + 1 < self.lines() { self.start(l + 1) } else { self.len() } }

    pub fn state(&self, l: usize) -> u8 { self.st[if l < self.lgs { l } else { l + self.lge - self.lgs }] }

    pub fn set_state(&mut self, l: usize, s: u8) {
        let i = if l < self.lgs { l } else { l + self.lge - self.lgs };
        self.st[i] = s;
    }

    pub fn line_of(&self, p: usize) -> usize {
        let (mut a, mut b) = (0, self.lines());
        while b - a > 1 {
            let m = a + (b - a) / 2;
            if self.start(m) <= p { a = m } else { b = m }
        }
        a
    }

    /// Borrowed unless the range lies across the gap.
    pub fn slice(&self, a: usize, b: usize) -> Cow<'_, [u8]> {
        let g = self.ge - self.gs;
        if b <= self.gs {
            Cow::Borrowed(&self.buf[a..b])
        } else if a >= self.gs {
            Cow::Borrowed(&self.buf[a + g..b + g])
        } else {
            Cow::Owned([&self.buf[a..self.gs], &self.buf[self.ge..b + g]].concat())
        }
    }

    pub fn line(&self, l: usize) -> Cow<'_, [u8]> { self.slice(self.start(l), self.end(l)) }

    /// The whole text in one piece.
    pub fn all(&mut self) -> &[u8] {
        self.gap_to(self.len());
        &self.buf[..self.gs]
    }

    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&self.buf[..self.gs])?;
        w.write_all(&self.buf[self.ge..])
    }

    pub fn gap_to(&mut self, p: usize) {
        let n = self.len();
        if p < self.gs {
            let k = self.gs - p;
            self.buf.copy_within(p..self.gs, self.ge - k);
            self.ge -= k;
            self.gs = p;
            while self.lo[self.lgs - 1] as usize > p {
                self.lgs -= 1;
                self.lge -= 1;
                self.lo[self.lge] = (n - self.lo[self.lgs] as usize) as u32;
                self.st[self.lge] = self.st[self.lgs];
            }
        } else if p > self.gs {
            let k = p - self.gs;
            self.buf.copy_within(self.ge..self.ge + k, self.gs);
            self.ge += k;
            self.gs = p;
            while self.lge < self.lo.len() && n - self.lo[self.lge] as usize <= p {
                self.lo[self.lgs] = (n - self.lo[self.lge] as usize) as u32;
                self.st[self.lgs] = self.st[self.lge];
                self.lgs += 1;
                self.lge += 1;
            }
        }
    }

    fn room(&mut self, n: usize) {
        if self.ge - self.gs >= n { return }
        let old = self.buf.len();
        let add = n + old / 8 + 65536;
        self.buf.reserve_exact(add);
        self.buf.resize(old + add, 0);
        self.buf.copy_within(self.ge..old, self.ge + add);
        self.ge += add;
    }

    fn line_room(&mut self) {
        if self.lge > self.lgs { return }
        let old = self.lo.len();
        let add = old / 8 + LGAP;
        self.lo.resize(old + add, 0);
        self.st.resize(old + add, 0);
        self.lo.copy_within(self.lge..old, self.lge + add);
        self.st.copy_within(self.lge..old, self.lge + add);
        self.lge += add;
    }

    /// The line at the gap changed; count: so does the number of lines.
    fn touch(&mut self, count: bool) {
        let l = self.lgs - 1;
        self.known = self.known.min(l);
        self.dirty.0 = self.dirty.0.min(l);
        self.dirty.1 = if count { usize::MAX } else { self.dirty.1.max(l) };
    }

    pub fn insert(&mut self, p: usize, s: &[u8]) {
        self.gap_to(p);
        self.room(s.len());
        let mut q = memchr(b'\n', s);
        self.touch(q.is_some());
        self.buf[p..p + s.len()].copy_from_slice(s);
        while let Some(i) = q {
            self.line_room();
            self.lo[self.lgs] = (p + i + 1) as u32;
            self.lgs += 1;
            q = memchr(b'\n', &s[i + 1..]).map(|k| i + 1 + k);
        }
        self.gs += s.len();
    }

    pub fn delete(&mut self, p: usize, n: usize) {
        self.gap_to(p);
        let (total, mut e) = (self.len(), self.lge);
        assert!(p + n <= total);
        while e < self.lo.len() && total - self.lo[e] as usize <= p + n { e += 1 }
        self.touch(e != self.lge);
        self.lge = e;
        self.ge += n;
    }
}

struct Op { data: usize, pos: usize, n: usize, group: u32, before: usize, insert: bool }

/// Undo log. Operations of one group are undone together.
#[derive(Default)]
pub struct Undo {
    ops: Vec<Op>,
    data: Vec<u8>,
    now: usize,
    saved: Option<usize>, // position of the state on disk, None: no longer reachable
    pub group: u32,
}

impl Undo {
    pub fn new() -> Undo { Undo { saved: Some(0), ..Undo::default() } }
    pub fn modified(&self) -> bool { self.saved != Some(self.now) }
    pub fn mark_saved(&mut self) { self.saved = Some(self.now) }

    fn push(&mut self, insert: bool, pos: usize, s: &[u8], before: usize) {
        match self.ops.last_mut() {
            Some(o) if insert && o.insert && o.group == self.group && o.pos + o.n == pos => o.n += s.len(),
            _ => self.ops.push(Op { data: self.data.len(), pos, n: s.len(), group: self.group, before, insert }),
        }
        self.data.extend_from_slice(s);
        self.now = self.ops.len();
    }

    /// Replaces n bytes at p by s; cur is where undo puts the cursor.
    pub fn change(&mut self, t: &mut Text, p: usize, n: usize, s: &[u8], cur: usize) {
        if self.now < self.ops.len() {
            if self.saved.is_some_and(|s| s > self.now) { self.saved = None }
            self.data.truncate(self.ops[self.now].data);
            self.ops.truncate(self.now);
        }
        if n > 0 {
            self.push(false, p, &t.slice(p, p + n), cur);
            t.delete(p, n);
        }
        if !s.is_empty() {
            self.push(true, p, s, cur);
            t.insert(p, s);
        }
    }

    pub fn undo(&mut self, t: &mut Text) -> Option<usize> {
        let g = self.ops[..self.now].last()?.group;
        let mut cur = 0;
        while self.now > 0 && self.ops[self.now - 1].group == g {
            self.now -= 1;
            let o = &self.ops[self.now];
            if o.insert { t.delete(o.pos, o.n) } else { t.insert(o.pos, &self.data[o.data..o.data + o.n]) }
            cur = o.before;
        }
        Some(cur)
    }

    pub fn redo(&mut self, t: &mut Text) -> Option<usize> {
        let g = self.ops.get(self.now)?.group;
        let mut cur = 0;
        while let Some(o) = self.ops.get(self.now).filter(|o| o.group == g) {
            if o.insert { t.insert(o.pos, &self.data[o.data..o.data + o.n]) } else { t.delete(o.pos, o.n) }
            cur = if o.insert { o.pos + o.n } else { o.pos };
            self.now += 1;
        }
        Some(cur)
    }
}
