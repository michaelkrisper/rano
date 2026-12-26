//! Random edits against a naive model: text, line index, undo, highlighter state.
//! The editor as a whole is tested by cano's tests/e2e.py.

use crate::hl::Hl;
use crate::text::{Text, Undo};

const BITS: [&str; 34] = [
    "a", "rb", " ", "\n", "\n\n", "\"", "'", "`", "/*", "*/", "//", "#", "\"\"\"", "'''", "r#\"", "\"#", "<!--", "-->", "<a b=", ">", "--[[", "]]",
    "\\", "$x", "${y}", "0x1f", "ä", "👍🏽", "\t", "key: ", "k = ", "[s]", "- ", "```",
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

fn check(t: &Text, want: &[u8]) {
    assert_eq!(&*t.slice(0, t.len()), want);
    let mut l = 0;
    for (i, &c) in want.iter().enumerate() {
        assert_eq!(t.line_of(i), l);
        if c == b'\n' { assert_eq!(t.end(l), i); l += 1; assert_eq!(t.start(l), i + 1) }
    }
    assert_eq!((t.lines(), t.end(l)), (l + 1, want.len()));
}

fn check_states(t: &mut Text, hl: &Hl, upto: usize) {
    for k in t.known..upto { let s = hl.line(&t.line(k), t.state(k), None); t.set_state(k + 1, s); t.known = k + 1 }
    let mut st = 0;
    for l in 0..t.lines() {
        if l <= t.known { assert_eq!(t.state(l), st, "line {l}") }
        let s = t.line(l);
        let next = hl.line(&s, st, None);
        assert_eq!(hl.line(&s, st, Some(&mut vec![0; s.len()])), next, "{}", String::from_utf8_lossy(&s));
        st = next;
    }
}

#[test]
fn model() {
    for (seed, hl) in Hl::all().collect::<Vec<_>>().iter().cycle().take(300).enumerate() {
        let mut r = Rng(seed as u64 * 7919 + 1);
        let (mut t, mut u) = (Text::new(vec![0; 64], 64), Undo::new());
        let (mut hist, mut now) = (vec![Vec::new()], 0);
        for _ in 0..200 {
            match r.below(10) {
                0..=6 => {
                    let p = r.below(t.len() + 1);
                    let n = if r.below(3) == 0 { r.below(20).min(t.len() - p) } else { 0 };
                    let s: String = (0..r.below(4)).map(|_| BITS[r.below(BITS.len())]).collect();
                    if n == 0 && s.is_empty() { continue }
                    u.group += 1;
                    u.change(&mut t, p, n, s.as_bytes(), p);
                    hist.truncate(now + 1);
                    let mut m: Vec<u8> = hist[now].clone();
                    m.splice(p..p + n, s.bytes());
                    hist.push(m);
                    now += 1;
                }
                7 => { assert_eq!(u.undo(&mut t).is_some(), now > 0); now = now.saturating_sub(1) }
                8 => if u.redo(&mut t).is_some() { now += 1 } else { assert_eq!(now + 1, hist.len()) },
                _ => t.gap_to(r.below(t.len() + 1)),
            }
            check(&t, &hist[now]);
            assert_eq!(u.modified(), now != 0);
            let l = r.below(t.lines());
            check_states(&mut t, hl, l);
        }
    }
}
