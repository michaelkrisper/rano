//! What counts as one character on the screen, and how wide it is.

use std::ffi::c_int;

pub const TAB: usize = 4;

extern "C" {
    fn wcwidth(c: libc::wchar_t) -> c_int;
}

/// Code point at the start of s and its length; None (length 1) if it is not UTF-8.
pub fn decode(s: &[u8]) -> (Option<u32>, usize) {
    let b = s[0];
    if b < 0x80 { return (Some(b.into()), 1) }
    let k = if b >= 0xf0 { 4 } else if b >= 0xe0 { 3 } else { 2 };
    match s.get(..k).and_then(|s| std::str::from_utf8(s).ok()).and_then(|s| s.chars().next()) {
        Some(c) if c.len_utf8() == k => (Some(c as u32), k),
        _ => (None, 1),
    }
}

/// Columns of a code point, None: not printable.
fn width(c: Option<u32>) -> Option<usize> {
    match c? {
        c @ 0..=0x2ff => ((0x20..0x7f).contains(&c) || c >= 0xa0).then_some(1),
        c => usize::try_from(unsafe { wcwidth(c as libc::wchar_t) }).ok(),
    }
}

pub struct Cluster {
    pub len: usize,
    pub width: usize,
    /// Must not reach the terminal as is: control byte, broken UTF-8.
    pub odd: bool,
}

/// The screen character at the start of s: base plus combining marks, joined
/// emoji, flags.
#[inline]
pub fn cluster(s: &[u8]) -> Cluster {
    let b = s[0];
    if (0x20..0x7f).contains(&b) && s.get(1).is_none_or(|&c| c < 0x80) { return Cluster { len: 1, width: 1, odd: false } }
    long_cluster(s)
}

fn long_cluster(s: &[u8]) -> Cluster {
    let (first, mut len) = decode(s);
    let mut w = match width(first) {
        Some(w) if w > 0 => w,
        _ => return Cluster { len, width: if s[0] < 0x20 || s[0] == 0x7f { 2 } else { 1 }, odd: true },
    };
    let flag = |c: u32| (0x1f1e6..=0x1f1ff).contains(&c);
    let (first, mut prev) = (first.unwrap_or(0), first.unwrap_or(0));
    while s.get(len).is_some_and(|&b| b >= 0x80) {
        let (c, l) = decode(&s[len..]);
        let Some(w2) = width(c) else { break };
        let c = c.unwrap_or(0);
        if c == 0xfe0f || (prev == 0x200d && c >= 0x2190 && w2 > 0) || (len == 4 && flag(first) && flag(c)) {
            w = 2;
        } else if w2 != 0 && !(0x1f3fb..=0x1f3ff).contains(&c) {
            break;
        }
        len += l;
        prev = c;
    }
    Cluster { len, width: w, odd: false }
}

/// Moves over the character at s[i]; returns the next index and column.
#[inline]
pub fn advance(s: &[u8], i: usize, col: usize) -> (usize, usize) {
    if s[i] == b'\t' { return (i + 1, col + TAB - col % TAB) }
    let c = cluster(&s[i..]);
    (i + c.len, col + c.width)
}

pub fn is_word(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 }
pub fn is_space(b: u8) -> bool { matches!(b, b' ' | b'\t' | b'\n') }

/// Appends s to o without anything the terminal could misunderstand, at most max
/// columns; returns the columns used.
pub fn put_safe(o: &mut Vec<u8>, s: &[u8], max: usize) -> usize {
    let (mut i, mut used) = (0, 0);
    while i < s.len() {
        let c = cluster(&s[i..]);
        let w = if c.odd { 1 } else { c.width };
        if used + w > max { break }
        o.extend_from_slice(if c.odd { b"?" } else { &s[i..i + c.len] });
        used += w;
        i += c.len;
    }
    used
}

pub fn columns(s: &[u8]) -> usize { put_safe(&mut Vec::new(), s, usize::MAX) }
