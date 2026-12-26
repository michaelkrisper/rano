//! Highlighting: a line scanner driven by the table LANGS. One state byte per line
//! carries open comments and strings over.

use crate::chars::{decode, is_space, is_word};
use crate::text::{memchr, memmem};

/// Longer lines stay uncoloured.
const MAX_LINE: usize = 1 << 20;

pub const DEF: u8 = 0;
const COM: u8 = 1;
const STR: u8 = 2;
const NUM: u8 = 3;
const KEY: u8 = 4;
const TYP: u8 = 5;
const FUN: u8 = 6;
const TAG: u8 = 7;
pub const SGR: [&str; 8] = ["39", "38;5;245", "32", "33", "35", "36", "34", "34"];

const MLDQ: u32 = 1; // "..." may span lines
const MLBT: u32 = 2; // so may backticks
const TRIPLE: u32 = 4; // Python quotes
const RUSTQ: u32 = 8; // 'a is a lifetime, r#""# a raw string
const LAX: u32 = 16; // a quote counts only if it closes and follows no letter
const VAR: u32 = 32; // $var
const PRE: u32 = 64; // #include
const HASHWS: u32 = 128; // a comment needs whitespace in front
const COLKEY: u32 = 256; // key:
const EQKEY: u32 = 512; // key =
const SECT: u32 = 1024; // [section]
const FIRSTW: u32 = 2048; // first word of the line
const CALLS: u32 = 4096;
const NOCASE: u32 = 8192;
const DASH: u32 = 16384;
const RAWBT: u32 = 32768;
const MD: u32 = 1 << 16;
const XML: u32 = 1 << 17;
const DIFF: u32 = 1 << 18;
const USETAB: u32 = 1 << 19;

struct Lang {
    names: &'static str,
    line: &'static str,
    open: &'static str,
    close: &'static str,
    quotes: &'static str,
    flags: u32,
    words: &'static str,
    types: &'static str,
}

#[rustfmt::skip]
static LANGS: [Lang; 19] = [
    Lang {
        names: " .c .h .cc .cpp .cxx .hpp .hh .ino .glsl ",
        line: "//", open: "/*", close: "*/", quotes: "\"'", flags: PRE | CALLS,
        words: " alignas auto break case catch class const constexpr continue default delete do else enum explicit extern false for friend goto if inline namespace new noexcept nullptr operator override private protected public register restrict return sizeof static static_assert struct switch template this throw true try typedef typename union using virtual volatile while NULL ",
        types: " bool char double float int int8_t int16_t int32_t int64_t long off_t short signed size_t ssize_t uint8_t uint16_t uint32_t uint64_t unsigned void wchar_t string vector ",
    },
    Lang {
        names: " .rs ",
        line: "//", open: "/*", close: "*/", quotes: "\"'", flags: MLDQ | RUSTQ | CALLS,
        words: " as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self static struct super trait true type unsafe use where while ",
        types: " Self bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize Box Err None Ok Option Result Some String Vec ",
    },
    Lang {
        names: " .py .pyi SConstruct ",
        line: "#", open: "", close: "", quotes: "\"'", flags: TRIPLE | CALLS,
        words: " False None True and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield ",
        types: " bool bytes dict float int list object self set str tuple ",
    },
    Lang {
        names: " .js .mjs .cjs .jsx .ts .tsx .mts ",
        line: "//", open: "/*", close: "*/", quotes: "\"'`", flags: MLBT | CALLS,
        words: " abstract as async await break case catch class const continue default delete do else enum export extends false finally for from function get if implements import in instanceof interface let new null of private protected public readonly return set static super switch this throw true try type typeof undefined var void while yield ",
        types: " Array Boolean Date Error JSON Map Math Number Object Promise RegExp Set String any boolean never number string unknown ",
    },
    Lang {
        names: " .json .jsonc .webmanifest .map ",
        line: "//", open: "/*", close: "*/", quotes: "\"", flags: COLKEY,
        words: " true false null ",
        types: "",
    },
    Lang {
        names: " .java .kt .kts .cs .swift .gradle .dart .scala ",
        line: "//", open: "/*", close: "*/", quotes: "\"'", flags: CALLS,
        words: " abstract as assert break by case catch class companion const constructor continue data default do else enum extends false final finally for foreach fun func get guard if implements import in init instanceof interface internal is lateinit let native new null object open operator out override package private protected public readonly record return sealed set static struct super suspend switch synchronized this throw throws transient true try typealias using val var volatile when where while yield ",
        types: " Any Array Boolean Byte Char Double Float Int Integer List Long Map Object Set Short String Unit bool boolean byte char double float int long short string void ",
    },
    Lang {
        names: " .go ",
        line: "//", open: "/*", close: "*/", quotes: "\"'`", flags: MLBT | RAWBT | CALLS | USETAB,
        words: " break case chan const continue default defer else fallthrough false for func go goto if import interface iota map nil package range return select struct switch true type var ",
        types: " any bool byte error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr ",
    },
    Lang {
        names: " .sh .bash .zsh .ash .env .bashrc .bash_profile .bash_logout .profile .zshrc .blerc .install .ebuild PKGBUILD bashrc bash_profile blerc profile ",
        line: "#", open: "", close: "", quotes: "\"'", flags: VAR | HASHWS,
        words: " alias break case continue declare do done elif else esac eval exec exit export fi for function if in local readonly return select set shift shopt source then trap unalias unset until while ",
        types: "",
    },
    Lang {
        names: " .lua ",
        line: "--", open: "--[[", close: "]]", quotes: "\"'", flags: CALLS,
        words: " and break do else elseif end false for function goto if in local nil not or repeat return then true until while ",
        types: "",
    },
    Lang {
        names: " .sql ",
        line: "--", open: "/*", close: "*/", quotes: "'\"", flags: NOCASE | CALLS,
        words: " add all alter and as asc between by case check column commit constraint create cross database default delete desc distinct drop else end exists foreign from full group having if in index inner insert into is join key left like limit not null offset on or order outer primary references replace returning right rollback select set table then transaction trigger union unique update using values view when where with ",
        types: " bigint blob boolean char date decimal int integer json numeric real serial text timestamp varchar ",
    },
    Lang {
        names: " .html .htm .xml .svg .xhtml .vue .svelte .plist .ui ",
        line: "", open: "<!--", close: "-->", quotes: "\"'", flags: XML,
        words: "",
        types: "",
    },
    Lang {
        names: " .css .scss .less ",
        line: "", open: "/*", close: "*/", quotes: "\"'", flags: DASH,
        words: " important ",
        types: "",
    },
    Lang {
        names: " .yml .yaml ",
        line: "#", open: "", close: "", quotes: "\"'", flags: LAX | HASHWS | COLKEY,
        words: " true false null yes no on off ",
        types: "",
    },
    Lang {
        names: " .toml .ini .service .timer .socket .mount .target .path .network .netdev .desktop .properties .editorconfig .gitconfig ",
        line: "#", open: "", close: "", quotes: "\"'", flags: LAX | HASHWS | EQKEY | SECT,
        words: " true false yes no ",
        types: "",
    },
    Lang {
        names: " .md .markdown ",
        line: "", open: "", close: "", quotes: "", flags: MD,
        words: "",
        types: "",
    },
    Lang {
        names: " .diff .patch ",
        line: "", open: "", close: "", quotes: "", flags: DIFF,
        words: "",
        types: "",
    },
    Lang {
        names: " Makefile makefile GNUmakefile .mk ",
        line: "#", open: "", close: "", quotes: "\"'", flags: LAX | VAR | HASHWS | COLKEY | EQKEY | USETAB,
        words: " define else endef endif export ifdef ifeq ifndef ifneq include ",
        types: "",
    },
    Lang {
        names: " COMMIT_EDITMSG MERGE_MSG TAG_EDITMSG ",
        line: "#", open: "", close: "", quotes: "", flags: HASHWS,
        words: "",
        types: "",
    },
    Lang {
        names: " .conf .cfg .rules .nanorc .inputrc .gitignore .gitattributes .caddy .nft Caddyfile Dockerfile Containerfile config nanorc fstab hosts ",
        line: "#", open: "", close: "", quotes: "\"'", flags: LAX | VAR | HASHWS | EQKEY | SECT | FIRSTW,
        words: " true false yes no on off ",
        types: "",
    },
];

fn by_name(name: &str) -> Option<&'static Lang> {
    let k = format!(" {name} ");
    LANGS.iter().find(|l| l.names.contains(&k))
}

pub struct Hl {
    lang: &'static Lang,
    plain: [bool; 256], // bytes that cannot change the state
    multi: bool,        // the language has constructs across lines
}

fn has(s: &[u8], i: usize, t: &str) -> bool { !t.is_empty() && s[i..].starts_with(t.as_bytes()) }

fn run(s: &[u8], mut i: usize, f: impl Fn(u8) -> bool) -> usize {
    while i < s.len() && f(s[i]) { i += 1 }
    i
}

fn find(s: &[u8], from: usize, t: &str) -> Option<usize> { memmem(&s[from..], t.as_bytes()).map(|i| from + i) }

fn var_end(s: &[u8], i: usize) -> usize {
    match s.get(i + 1) {
        Some(b'{') => (run(s, i, |c| c != b'}') + 1).min(s.len()),
        Some(&c) if is_word(c) => run(s, i + 1, is_word),
        Some(c) if b"@#?*!$<^-".contains(c) => i + 2,
        _ => i + 1,
    }
}

/// Colour per byte; None if only the state counts.
struct Paint<'a>(Option<&'a mut [u8]>);

impl Paint<'_> {
    fn on(&self) -> bool { self.0.is_some() }
    fn set(&mut self, a: usize, b: usize, c: u8) { if let Some(p) = &mut self.0 { p[a..b].fill(c) } }
}

impl Hl {
    pub fn pick(path: &[u8], first: &[u8]) -> Option<Hl> {
        let path = String::from_utf8_lossy(path);
        let first = String::from_utf8_lossy(&first[..first.len().min(127)]);
        let base = path.rsplit('/').next().unwrap_or("");
        let ext = base.rfind('.').and_then(|i| by_name(&base[i..]));
        let bang = || {
            let l = first.strip_prefix("#!")?;
            let any = |w: &[&str]| w.iter().any(|w| l.contains(w));
            by_name(if any(&["python"]) { ".py" } else if any(&["node", "bun", "deno"]) { ".js" }
                    else if any(&["lua"]) { ".lua" } else if any(&["sh"]) { ".sh" } else { return None })
        };
        let etc = || if path.starts_with("/etc/") { by_name(".conf") } else { None };
        Some(Hl::new(by_name(base).or(ext).or_else(bang).or_else(etc)?))
    }

    #[cfg(test)]
    pub fn all() -> impl Iterator<Item = Hl> { LANGS.iter().map(Hl::new) }

    fn new(lang: &'static Lang) -> Hl {
        let mut plain = [true; 256];
        for q in lang.quotes.bytes().chain(lang.line.bytes().take(1)).chain(lang.open.bytes().take(1)) { plain[q as usize] = false }
        if lang.flags & RUSTQ != 0 { for c in *b"rb" { plain[c as usize] = false } }
        let multi = !lang.open.is_empty() || lang.flags & (MLDQ | MLBT | TRIPLE | RUSTQ | MD | XML) != 0;
        Hl { lang, plain, multi }
    }

    pub fn wants_tabs(&self) -> bool { self.is(USETAB) }
    fn is(&self, f: u32) -> bool { self.lang.flags & f != 0 }

    fn listed(&self, list: &str, w: &[u8]) -> bool {
        let mut k = [b' '; 24];
        if list.is_empty() || w.len() > 20 { return false }
        k[1..=w.len()].copy_from_slice(w);
        if self.is(NOCASE) { k.make_ascii_lowercase() }
        memmem(list.as_bytes(), &k[..w.len() + 2]).is_some()
    }

    /// States: 0 none, 1 comment, 2/3 triple " ', 4/5/6 " ' backtick, 8+n raw string
    /// with n hashes. Returns one past the closing quote, None if it stays open.
    fn string_end(&self, s: &[u8], mut i: usize, st: u8) -> Option<usize> {
        let q = match st { 2 | 4 | 8.. => b'"', 6 => b'`', _ => b'\'' };
        let esc = st < 8 && !(st == 5 && self.is(VAR)) && !(st == 6 && self.is(RAWBT));
        while i < s.len() {
            if s[i] == b'\\' && esc { i += 2; continue }
            i += 1;
            if s[i - 1] != q { continue }
            if st < 4 {
                if s[i..].starts_with(&[q, q]) { return Some(i + 2) }
                continue;
            }
            let h = st.saturating_sub(8) as usize;
            if s.len() - i >= h && s[i..i + h].iter().all(|&c| c == b'#') { return Some(i + h) }
        }
        None
    }

    /// End of the key in front of : or =.
    fn key_end(&self, s: &[u8], b: usize) -> Option<usize> {
        for j in b..s.len() {
            match s[j] {
                b'=' if self.is(EQKEY) => {
                    let trail = s[b..j].iter().rev().take_while(|c| b" \t+?:".contains(c)).count();
                    return Some(j - trail).filter(|&j| j > 0);
                }
                b':' if self.is(COLKEY) && s.get(j + 1).is_none_or(|&c| c == b' ') => return Some(j).filter(|&j| j > 0),
                c if is_word(c) || b" \t-./$()%@*~+?:[]".contains(&c) => {}
                _ => return None,
            }
        }
        None
    }

    /// Scans a line that starts in state st, returns the state after it.
    pub fn line(&self, s: &[u8], st: u8, colors: Option<&mut [u8]>) -> u8 {
        let mut p = Paint(colors);
        p.set(0, s.len(), DEF);
        if s.len() > MAX_LINE { return st }
        if !p.on() && !self.multi { return 0 }
        if self.is(MD) { return markdown(s, st, p) }
        if self.is(XML) { return xml(s, st, p) }
        if self.is(DIFF) {
            p.set(0, s.len(), match s.first() { Some(b'+') => STR, Some(b'-') => KEY, Some(b'@') => FUN, Some(b' ') => DEF, _ => COM });
            return 0;
        }
        let g = self.lang;
        let n = s.len();
        let mut i = 0;
        if st == 1 {
            let e = find(s, 0, g.close).map(|e| e + g.close.len());
            i = e.unwrap_or(n);
            p.set(0, i, COM);
            if e.is_none() { return 1 }
        } else if st > 0 {
            let e = self.string_end(s, 0, st);
            i = e.unwrap_or(n);
            p.set(0, i, STR);
            if e.is_none() { return st }
        } else if p.on() {
            match self.line_head(s, &mut p) { Some(j) => i = j, None => return 0 }
        }
        while i < n {
            let ch = s[i];
            if !p.on() && self.plain[ch as usize] { i += 1; continue }
            let mut j = i + 1;
            if has(s, i, g.open) {
                let e = find(s, i + g.open.len(), g.close).map(|e| e + g.close.len());
                j = e.unwrap_or(n);
                p.set(i, j, COM);
                if e.is_none() { return 1 }
            } else if has(s, i, g.line) && (!self.is(HASHWS) || i == 0 || is_space(s[i - 1]) || s[i - 1] == b';') {
                p.set(i, n, COM);
                return 0;
            } else if g.quotes.as_bytes().contains(&ch) {
                let mut t = match ch { b'"' => 4, b'\'' => 5, _ => 6 };
                if self.is(LAX) && i > 0 && is_word(s[i - 1]) { i += 1; continue }
                if self.is(RUSTQ) && t == 5 {
                    let lit = match s.get(i + 1) { None => false, Some(b'\\') => true, _ => s.get(i + 1 + decode(&s[i + 1..]).1) == Some(&b'\'') };
                    if !lit {
                        j = run(s, i + 1, is_word);
                        p.set(i, j, TYP);
                        i = j;
                        continue;
                    }
                }
                let triple = self.is(TRIPLE) && s[i + 1..].starts_with(&[ch, ch]);
                if triple { t -= 2 }
                let Some(e) = self.string_end(s, if triple { i + 3 } else { i + 1 }, t) else {
                    if self.is(LAX) { i += 1; continue }
                    p.set(i, n, STR);
                    return if t < 4 || (t == 4 && self.is(MLDQ)) || (t == 6 && self.is(MLBT)) { t } else { 0 };
                };
                j = e;
                p.set(i, j, STR);
                if p.on() && self.is(COLKEY) && s.get(run(s, j, |c| c == b' ')) == Some(&b':') { p.set(i, j, TAG) }
                if p.on() && self.is(VAR) && t == 4 {
                    let mut k = i + 1;
                    while k + 1 < j {
                        match s[k] {
                            b'\\' => k += 2,
                            b'$' => { let v = var_end(&s[..j - 1], k); p.set(k, v, TAG); k = v }
                            _ => k += 1,
                        }
                    }
                }
            } else if is_word(ch) && !ch.is_ascii_digit() {
                j = run(s, j, |c| is_word(c) || (c == b'-' && self.is(DASH)));
                let raw = self.is(RUSTQ) && (&s[i..j] == b"r" || &s[i..j] == b"br") && (i == 0 || !is_word(s[i - 1]));
                let h = if raw { run(s, j, |c| c == b'#') - j } else { 0 };
                if raw && s.get(j + h) == Some(&b'"') && h < 200 {
                    let e = self.string_end(s, j + h + 1, 8 + h as u8);
                    p.set(i, e.unwrap_or(n), STR);
                    match e { Some(e) => i = e, None => return 8 + h as u8 }
                    continue;
                }
                if p.on() {
                    let (w, next) = (&s[i..j], s.get(j));
                    let c = if self.is(TRIPLE) && w.len() <= 2 && matches!(next, Some(b'"' | b'\'')) { STR }
                        else if self.listed(g.words, w) { KEY }
                        else if self.listed(g.types, w) { TYP }
                        else if self.is(CALLS) && next == Some(&b'(') { FUN }
                        else if (self.is(VAR) && next == Some(&b'=')) || (self.is(DASH) && next == Some(&b':')) { TAG }
                        else { DEF };
                    p.set(i, j, c);
                }
            } else if ch.is_ascii_digit() || (ch == b'#' && self.is(DASH)) {
                while j < n && (is_word(s[j]) || (s[j] == b'.' && s.get(j + 1).is_some_and(u8::is_ascii_digit))) { j += 1 }
                p.set(i, j, NUM);
            } else if ch == b'$' && self.is(VAR) {
                j = var_end(s, i);
                p.set(i, j, TAG);
            } else if ch == b'@' && !self.is(RUSTQ) {
                j = run(s, j, is_word);
                if j > i + 1 { p.set(i, j, TYP) }
            }
            i = j;
        }
        0
    }

    /// Things that count only at the start of a line. Returns where to go on,
    /// None: line done.
    fn line_head(&self, s: &[u8], p: &mut Paint) -> Option<usize> {
        let mut b = run(s, 0, |c| c == b' ' || c == b'\t');
        let Some(&c) = s.get(b) else { return Some(0) };
        if c == b'#' {
            if !self.is(PRE) { return Some(0) }
            let e = run(s, run(s, b + 1, |c| c == b' '), is_word);
            p.set(b, e, KEY);
            return Some(e);
        }
        if c == b'[' && self.is(SECT) && s.ends_with(b"]") && memchr(b',', s).is_none() {
            p.set(b, s.len(), TYP);
            return None;
        }
        if self.is(COLKEY) { while has(s, b, "- ") { b += 2 } }
        if self.is(COLKEY | EQKEY) && self.lang.open.is_empty() {
            if let Some(e) = self.key_end(s, b) {
                p.set(b, e.max(b), TAG);
                return Some(e);
            }
        }
        if self.is(FIRSTW) && is_word(c) {
            let e = run(s, b, |c| !is_space(c));
            p.set(b, e, KEY);
            return Some(e);
        }
        Some(0)
    }
}

fn markdown(s: &[u8], st: u8, mut p: Paint) -> u8 {
    let n = s.len();
    let mut i = run(s, 0, |c| c == b' ');
    if has(s, i, "```") || has(s, i, "~~~") { p.set(0, n, STR); return (st == 0).into() }
    if st > 0 { p.set(0, n, STR); return 1 }
    if !p.on() || i == n { return 0 }
    if s[i] == b'#' { p.set(0, n, KEY); return 0 }
    if s[i] == b'>' { p.set(0, n, COM); return 0 }
    if s.get(i + 1) == Some(&b' ') && b"-*+".contains(&s[i]) { p.set(i, i + 1, NUM); i += 1 }
    while i < n {
        let mut j = i + 1;
        if s[i] == b'`' {
            if let Some(e) = memchr(b'`', &s[j..]) { j += e + 1; p.set(i, j, STR) }
        } else if has(s, i, "**") {
            if let Some(e) = find(s, i + 2, "**") { j = e + 2; p.set(i, j, TYP) }
        } else if s[i] == b'[' {
            if let Some(m) = find(s, i, "](") {
                if let Some(e) = memchr(b')', &s[m..]) { j = m + e + 1; p.set(i, m + 1, FUN); p.set(m + 1, j, COM) }
            }
        }
        i = j;
    }
    0
}

/// State 2: inside a tag.
fn xml(s: &[u8], mut st: u8, mut p: Paint) -> u8 {
    let n = s.len();
    let name = |c: u8| is_word(c) || c == b'-' || c == b':';
    let mut i = 0;
    while i < n {
        let mut j = i + 1;
        if st == 1 || (st == 0 && has(s, i, "<!--")) {
            let e = find(s, i, "-->");
            j = e.map_or(n, |e| e + 3);
            p.set(i, j, COM);
            if e.is_none() { return 1 }
            st = 0;
        } else if st == 0 {
            let Some(e) = memchr(b'<', &s[i..]) else { return 0 };
            i += e;
            if has(s, i, "<!--") { continue }
            j = i + 1;
            if s.get(j).is_some_and(|&c| is_word(c) || b"/!?".contains(&c)) {
                j = run(s, j + 1, name);
                p.set(i, j, KEY);
                st = 2;
            }
        } else if s[i] == b'>' {
            p.set(i, j, KEY);
            st = 0;
        } else if s[i] == b'"' || s[i] == b'\'' {
            j = memchr(s[i], &s[j..]).map_or(n, |e| j + e + 1);
            p.set(i, j, STR);
        } else if is_word(s[i]) {
            j = run(s, j, name);
            p.set(i, j, TYP);
        } else if s[i] == b'/' || s[i] == b'?' {
            p.set(i, j, KEY);
        }
        i = j;
    }
    st
}
