"""Drives the editor in a pty with a minimal terminal behind it. Usage: e2e.py BINARY"""
import base64, fcntl, os, pty, random, re, select, shutil, signal, struct, subprocess, sys, tempfile, termios, time, unicodedata

BIN = os.path.abspath(sys.argv[1])
NAME = os.path.basename(BIN).split('-')[0]
TABS = False                    # may raw tabs reach the terminal?
LOCALE = 'C'                    # the editor must handle UTF-8 regardless
UP, DOWN, RIGHT, LEFT, HOME, END = '\x1b[A', '\x1b[B', '\x1b[C', '\x1b[D', '\x1b[H', '\x1b[F'
SR, SL, SD, SEND = '\x1b[1;2C', '\x1b[1;2D', '\x1b[1;2B', '\x1b[1;2F'
CR, CL, CHOME, CEND = '\x1b[1;5C', '\x1b[1;5D', '\x1b[1;5H', '\x1b[1;5F'
DEL, BTAB = '\x1b[3~', '\x1b[Z'
def ctrl(c): return chr(ord(c) & 31)
SAVE, QUIT, UNDO, REDO, COPY, CUT, PASTE, FIND, ALL, GOTO = map(ctrl, 'sqzycxvfag')
BS, ESC = '\x7f', '\x1b'

def w(c):
    if unicodedata.category(c) in ('Mn', 'Me', 'Cf'): return 0
    return 2 if unicodedata.east_asian_width(c) in 'WF' else 1

class Term:
    def __init__(s, args, rows=12, cols=60, osc=True, env=None):
        s.rows, s.cols, s.osc, s.clip, s.buf = rows, cols, osc, '', b''
        s.scr = [[' '] * cols for _ in range(rows)]; s.inv = [[False] * cols for _ in range(rows)]
        s.y = s.x = 0; s.rev = False; s.shown = True; s.alive = True; s.bytes = 0
        s.pid, s.fd = pty.fork()
        if s.pid == 0:
            time.sleep(.02)
            os.environ.update(TERM='foot', LANG=LOCALE, ASAN_OPTIONS='detect_leaks=0:log_path=/tmp/cano-asan', **(env or {}))
            os.execv(BIN, [BIN] + args)
        fcntl.ioctl(s.fd, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0))
        s.wait(lambda: '\x00ready' in s.flags(), 5)
    def flags(s): return '\x00ready' if any('Zeile' in l or ':' in l for l in s.text()[-1:]) else ''
    def text(s): return [''.join(c for c in r if c is not None).rstrip() for r in s.scr]
    def status(s): return s.text()[-1]
    def pump(s, t=.05):
        got = False
        while s.alive and select.select([s.fd], [], [], t)[0]:
            try: d = os.read(s.fd, 1 << 16)
            except OSError: d = b''
            if not d: s.alive = False; break
            got = True; s.bytes += len(d); s.buf += d; s.feed()
        return got
    def feed(s):
        while s.buf:
            b = s.buf
            if b[0] == 27:
                if len(b) < 2: return
                if b[1:2] == b'[':
                    m = re.match(rb'\x1b\[([?<>]?)([0-9;]*)([@-~])', b)
                    if not m: assert len(b) < 40, b[:60]; return
                    s.buf = b[m.end():]; s.csi(m[1], m[2].decode(), m[3].decode()); continue
                if b[1:2] == b']':
                    e = b.find(b'\x1b\\', 2)
                    if e < 0: return
                    s.buf = b[e + 2:]; o = b[2:e]
                    if o == b'52;c;?':
                        if s.osc: s.send(b'\x1b]52;c;' + base64.b64encode(s.clip.encode()) + b'\x1b\\')
                    elif o.startswith(b'52;c;'): s.clip = base64.b64decode(o[5:]).decode('utf8', 'replace')
                    continue
                raise AssertionError(b[:20])
            n = 1 if b[0] < 0x80 else 2 if b[0] < 0xe0 else 3 if b[0] < 0xf0 else 4
            if len(b) < n: return
            c = b[:n].decode(); s.buf = b[n:]          # raises on invalid UTF-8 reaching the terminal
            if c == '\r': s.x = 0; continue
            if c == '\n': s.y = min(s.y + 1, s.rows - 1); continue
            if c == '\t' and TABS: s.x = min((s.x // 8 + 1) * 8, s.cols - 1); continue
            assert n > 1 or b[0] >= 32, ('control byte on screen', b[:20])
            k = w(c)
            if k == 0 or c in '🏻🏼🏽🏾🏿':
                if s.x: s.scr[s.y][s.x - 1] = (s.scr[s.y][s.x - 1] or '') + c
                continue
            if s.x + k > s.cols: s.x = s.cols - k
            s.scr[s.y][s.x] = c; s.inv[s.y][s.x] = s.rev
            if k == 2: s.scr[s.y][s.x + 1] = None; s.inv[s.y][s.x + 1] = s.rev
            s.x += k
    def csi(s, q, a, f):
        v = [int(x or 0) for x in a.split(';')]
        if q:
            if f in 'hl' and v[0] == 25: s.shown = f == 'h'
            return
        if f == 'H': s.y, s.x = max(v[0], 1) - 1, (v[1] if len(v) > 1 else 1) - 1
        elif f == 'G': s.x = v[0] - 1
        elif f == 'K': s.scr[s.y] = [' '] * s.cols; s.inv[s.y] = [False] * s.cols
        elif f == 'J':
            for y in range(s.rows): s.scr[y] = [' '] * s.cols; s.inv[y] = [False] * s.cols
        elif f == 'm':
            i = 0
            while i < len(v):
                if v[i] == 38: i += 3; continue
                if v[i] == 0: s.rev = False
                if v[i] == 7: s.rev = True
                i += 1
        elif f == 't': pass
        else: raise AssertionError((q, a, f))
        assert 0 <= s.y < s.rows and 0 <= s.x <= s.cols, (a, f)
    def settle(s):
        while s.pump(.12): pass
    def send(s, b):
        if isinstance(b, str): b = b.encode()
        while b:
            select.select([], [s.fd], [], 5)
            n = os.write(s.fd, b[:2048]); b = b[n:]
            if b: s.pump(0)
    def keys(s, *ks):
        for k in ks:
            s.send(k); s.pump(.06)
        return s
    def wait(s, cond, t=3):
        e = time.time() + t
        while time.time() < e:
            s.pump(.02)
            if cond(): return True
        return False
    def resize(s, rows, cols):
        s.rows, s.cols = rows, cols
        s.scr = [[' '] * cols for _ in range(rows)]; s.inv = [[False] * cols for _ in range(rows)]
        fcntl.ioctl(s.fd, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0)); s.pump(.1)
    def code(s, t=5):
        e = time.time() + t
        while time.time() < e:
            s.pump(.02)
            p, st = os.waitpid(s.pid, os.WNOHANG)
            if p: os.close(s.fd); s.alive = False; return st
        os.kill(s.pid, 9); os.waitpid(s.pid, 0); os.close(s.fd)
        return 'hangs'
    def selected(s):
        return '\n'.join(''.join(c for c, i in zip(r, v) if i and c) for r, v in zip(s.scr[:-1], s.inv[:-1]) if any(v))

D = tempfile.mkdtemp(prefix='cano-e2e-')
F = os.path.join(D, 'f.txt')
def put(b, p=F):
    with open(p, 'wb') as f: f.write(b if isinstance(b, bytes) else b.encode())
def get(p=F):
    with open(p, 'rb') as f: return f.read()
def eq(a, b, what=''):
    if a != b: raise AssertionError(f'{what}\n  got  {a!r:.600}\n  want {b!r:.600}')
def edit(src, *ks, want=None, f=F, end=(SAVE, QUIT), **kw):
    put(src, f); t = Term([f], **kw); t.keys(*ks, *end)
    eq(t.code(), 0, 'exit code'); 
    if want is not None: eq(get(f), want if isinstance(want, bytes) else want.encode(), 'file')
    return t

tests = []
def test(f): tests.append(f); return f

@test
def typing():
    edit('eins\nzwei\n', 'X', DOWN, END, '!', '\r', 'neu ä€😀', want='Xeins\nzwei!\nneu ä€😀\n')
@test
def deleting():
    edit('abc\ndef\n', DEL, END, DEL, BS, want='bdef\n')
    edit('a👍🏽b e\u0301x\n', RIGHT, RIGHT, BS, want='ab e\u0301x\n')
    edit('e\u0301x\n', RIGHT, BS, want='x\n')
    edit('👨‍👩‍👧x🇦🇹y\n', DEL, RIGHT, DEL, want='xy\n')
    edit('foo bar baz\n', END, '\x08', CHOME, '\x1b[3;5~', want='bar \n')
@test
def undo_redo():
    edit('a\n', *'foo', ' ', *'bar', UNDO, want='foo a\n')
    edit('a\n', *'foo', ' ', *'bar', UNDO, UNDO, REDO, want='foo a\n')
    edit('abc\n', END, BS, BS, UNDO, end=(QUIT,), want='abc\n')
    edit('abc\n', SR, SR, 'x', UNDO, 'y', want='abyc\n')
@test
def clipboard():
    edit('alpha äö\nbeta\n', SR, SR, SR, COPY, END, PASTE, want='alpha äöalp\nbeta\n')
    edit('a\nb\nc\n', DOWN, CUT, DOWN, PASTE, want='a\nc\nb\n')
    edit('a\nb\n', RIGHT, COPY, PASTE, want='a\na\nb\n')
    edit('abcdef\n', SR, SR, COPY, RIGHT, SR, SR, PASTE, want='ababef\n')
    put('x\n'); t = Term([F]); t.clip = 'von\r\naußen'; t.keys(PASTE, SAVE, QUIT); eq(t.code(), 0); eq(get(), 'von\naußenx\n'.encode())
    edit('ab\n', SR, COPY, PASTE, PASTE, want='aab\n', osc=False)
    put('x' * 300000 + '\n'); t = Term([F]); t.keys(ALL, COPY); t.wait(lambda: len(t.clip) == 300001); eq(len(t.clip), 300001)
    t.keys(CEND, PASTE); t.wait(lambda: '*' in t.status()); t.keys(SAVE, QUIT); eq(t.code(), 0); eq(len(get()), 600002)
@test
def bracketed_paste():
    edit('x\n', '\x1b[200~  a\r\tb\r\n  c\x1b[201~', want='  a\n\tb\n  cx\n')
    big = ''.join(f'zeile {i}\n' for i in range(200000))
    put(''); t = Term([F]); t0 = time.time(); t.send('\x1b[200~' + big + '\x1b[201~'); t.wait(lambda: '200001/' in t.status(), 20)
    t.keys(SAVE, QUIT); eq(t.code(), 0); eq(get(), big.encode())
@test
def indenting():
    edit('if x:\n    a\n', DOWN, END, '\r', 'b', want='if x:\n    a\n    b\n')
    edit('    a\n    b\n', '\t', want='        a\n    b\n')
    edit('a\nb\nc\n', SD, SD, '\t', BTAB, '\t', want='    a\n    b\nc\n')
    edit('\ta\n', END, '\r', '\t', 'b', want='\ta\n\t\tb\n')
    edit('x\n    ab', CEND, SL, SR, BTAB, BS, want='x\na')      # empty selection must not survive
    edit('    a\n', RIGHT, RIGHT, RIGHT, RIGHT, BS, want='a\n')
@test
def searching():
    edit('eins Haus\nzwei haus\nHÄUSER\n', FIND, *'haus', '\r', 'X', want='eins X\nzwei haus\nHÄUSER\n')
    edit('eins Haus\nzwei haus\nHÄUSER\n', FIND, *'haus', DOWN, '\r', 'X', want='eins Haus\nzwei X\nHÄUSER\n')
    edit('eins Haus\nzwei haus\nHÄUSER\n', FIND, *'Haus', '\r', FIND, '\r', 'X', want='eins X\nzwei haus\nHÄUSER\n')
    edit('eins Haus\nzwei haus\nHÄUSER\n', FIND, *'häus', '\r', 'X', want='eins Haus\nzwei haus\nXER\n')
    edit('a b a b a\n', FIND, 'a', FIND, FIND, UP, '\r', 'X', want='a b X b a\n')
    edit('a b A b a\n', FIND, 'a', '\r', FIND, '\r', FIND, '\r', 'X', want='a b A b X\n')     # ^F on a hit: the next one
    edit('a b a b a\n', FIND, 'a', '\r', FIND, 'b', '\r', 'X', want='a X a b a\n')
    edit('a b a b a\n', FIND, 'a', '\r', FIND, FIND, ESC, 'X', want='X b a b a\n')
    edit('ab ab ab\n', SR, SR, FIND, FIND, '\r', 'X', want='ab X ab\n')
    edit('ab ab ab\n', SR, SR, FIND, '\r', 'X', want='X ab ab\n')
    edit('b a a\n', FIND, 'a', '\r', CHOME, FIND, '\r', 'X', want='b X a\n')
    put('abc\nabd\n'); t = Term([F]); t.keys(FIND, 'zzz'); assert 'Nicht gefunden' in t.status(), t.status()
    t.keys(ESC); t.keys('X', SAVE, QUIT); eq(t.code(), 0); eq(get(), b'Xabc\nabd\n')
@test
def goto():
    many = ''.join(f'{i}\n' for i in range(1, 501))
    t = edit(many, GOTO, '250', '\r', 'X'); assert b'\nX250\n' in get()
    for arg in (['+77', F], [F + ':77']):
        put(many); t = Term(arg); t.keys('X', SAVE, QUIT); eq(t.code(), 0); assert b'\nX77\n' in get()
@test
def bytes_survive():
    raw = bytes(range(256)) * 3 + b'\xff\xfe\xc3'
    edit(raw, 'X', want=b'X' + raw)
    edit(b'a\r\nb\r\n', END, 'x', '\r', 'y', want=b'ax\r\ny\r\nb\r\n')
    edit(b'a\r\nb\n', 'x', want=b'xa\r\nb\n')
    edit('ohne', 'x', want='xohne')
    edit('\ufeffa\n', END, 'x', want='\ufeffax\n')
@test
def new_files():
    p = os.path.join(D, 'neu.txt')
    t = Term([p]); assert 'Neue Datei' in t.status(); t.keys('hallo', SAVE, QUIT); eq(t.code(), 0); eq(get(p), b'hallo\n')
    t = Term([]); t.keys('x', SAVE, *os.path.join(D, 'n2'), '\r', QUIT); eq(t.code(), 0); eq(get(os.path.join(D, 'n2')), b'x\n')
@test
def file_attributes():
    p, l = os.path.join(D, 'ziel'), os.path.join(D, 'link')
    put('a\n', p); os.chmod(p, 0o750); os.symlink('ziel', l)
    t = Term([l]); t.keys('x', SAVE, QUIT); eq(t.code(), 0)
    assert os.path.islink(l); eq(get(p), b'xa\n'); eq(os.stat(p).st_mode & 0o777, 0o750)
    h = os.path.join(D, 'hart'); os.link(p, h); t = Term([h]); t.keys('y', SAVE, QUIT); eq(t.code(), 0); eq(get(p), b'yxa\n')
    os.chmod(p, 0o440); t = Term([p]); assert 'Schreibgeschützt' in t.status(); t.keys('z', SAVE)
    assert 'Nicht gespeichert' in t.status(), t.status(); t.keys(QUIT, 'n'); eq(t.code(), 0); eq(get(p), b'yxa\n')
    left = [x for x in os.listdir(D) if x.startswith('.')]; eq(left, [], 'temp files')
@test
def outside_change():
    put('a\n'); t = Term([F]); t.keys('x'); put('anders\n'); t.keys(SAVE); assert 'außen' in t.status(), t.status()
    t.keys('n'); eq(get(), b'anders\n'); t.keys(SAVE, 'j'); eq(get(), b'xa\n'); t.keys(QUIT); eq(t.code(), 0)
@test
def quitting():
    edit('a\n', 'x', end=(QUIT, 'n'), want='a\n')
    edit('a\n', 'x', end=(QUIT, 'j'), want='xa\n')
    edit('a\n', 'x', QUIT, ESC, 'y', end=(QUIT, 'j'), want='xya\n')
@test
def mouse():
    m = lambda b, x, y, u='M': f'\x1b[<{b};{x};{y}{u}'
    edit('abc def\nghi\n', m(0, 7, 2), m(0, 7, 2, 'm'), 'X', want='abc def\nghXi\n')
    edit('abc def\nghi\n', m(0, 6, 1), m(32, 6, 2), m(0, 6, 2, 'm'), BS, want='ahi\n')
    edit('abc def\nghi\n', m(0, 10, 1), m(0, 10, 1, 'm'), m(0, 10, 1), m(0, 10, 1, 'm'), 'X', want='abc X\nghi\n')
    put(''.join(f'{i}\n' for i in range(1, 101))); t = Term([F]); t.keys(m(65, 5, 5), m(65, 5, 5)); eq(t.text()[0].split(), ['7', '7'])
    assert not t.shown; t.keys(m(64, 5, 5), m(64, 5, 5)); assert t.shown; t.keys(QUIT); eq(t.code(), 0)
@test
def display():
    put('\ta\x01\xe4b\n'.encode('latin1') + 'wide 漢字 x\n'.encode() + b'0123456789' * 20 + b'\n'); t = Term([F], cols=40)
    s = t.text(); eq(s[0], '  1     a^A\ufffdb'); eq(s[1], '  2 wide 漢字 x'); eq(len(s[2]), 40)
    t.keys(DOWN, DOWN, END); assert t.text()[2].endswith('9'), t.text()[2]; eq((t.y, t.scr[2][t.x - 1]), (2, '9'))
    t.keys(CHOME, SD); eq(t.selected(), '    a^A\ufffdb '); t.keys(QUIT); eq(t.code(), 0)
    t = Term([F], rows=2, cols=8); t.keys(DOWN, DOWN, END, 'x', UP, UP); t.resize(2, 1); t.resize(30, 200); assert 'wide' in t.text()[1]; t.keys(QUIT, 'n'); eq(t.code(), 0)
@test
def shortcuts():
    put('a\n')
    for cols in 60, 80, 100, 160:
        t = Term([F], cols=cols); s = t.status(); eq([k for k in 'SQFZYAXCVG' if '^' + k not in s], [], s); assert '^S Speichern' in s or cols < 80, s
        t.keys('\r'); assert '^S' in t.status() and t.status().endswith('^G Zeile 2/3'), t.status(); t.keys(QUIT, 'n'); eq(t.code(), 0)
    eq([k for k in ('Beenden', 'Suchen', 'Zurück', 'Vor', 'Alles', 'Ausschneiden', 'Kopieren', 'Einfügen') if k not in s], [], s)
@test
def rescue():
    put('a\n'); t = Term([F]); t.keys('gerettet '); os.kill(t.pid, signal.SIGHUP); t.code()
    eq(get(f'{F}.{NAME}-save'), b'gerettet a\n'); eq(get(), b'a\n'); os.remove(f'{F}.{NAME}-save')
@test
def small_updates():
    put(''.join(f'int x{i} = {i}; /* k */\n' for i in range(100)), F + '.c'); t = Term([F + '.c'], rows=50, cols=120)
    n = t.bytes; t.keys('a'); assert t.bytes - n < 600, t.bytes - n; t.keys(QUIT, 'n'); eq(t.code(), 0)
@test
def fuzz():
    ks = [UP, DOWN, RIGHT, LEFT, HOME, END, SR, SL, SD, SEND, CR, CL, CHOME, CEND, DEL, BTAB, UNDO, REDO, COPY, CUT, PASTE, ALL, BS, ESC,
          '\r', '\r', '\t', '\x08', '\x1b[5~', '\x1b[6~', '\x1b[5;2~', '\x1b[1;2A', 'a', 'b ', '"', "'", '/*', '*/', 'ä', '漢', '👍🏽', '👨‍👩‍👧', '#', '(', 'int x = 1;',
          FIND + 'a\r', FIND + FIND + '\r', FIND + 'zz' + ESC, GOTO + '3\r', '\x1b[<65;5;5M', '\x1b[<64;5;5M', '\x1b[200~x\r\n  y\x1b[201~', SAVE, '\x1b[1;3A', '\x1b[99;99;99z', '\x1bOq']
    here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    for seed, ext in enumerate(['.c', '.py', '.rs', '.sh', '.md', '.html', '.yml', '.js', '.txt', '.toml', '.css', '.mk']):
        if os.environ.get('SEED', str(seed)) != str(seed): continue
        r = random.Random(seed); p = F + ext
        put(open(__file__, 'rb').read()[:3000] if seed % 3 else 'a\n\tb "c\n/* d\n', p)
        t = Term([p], rows=r.randint(3, 20), cols=r.randint(8, 90))
        for i in range(60):
            for _ in range(6):
                x, y = r.randint(1, t.cols), r.randint(1, t.rows)
                k = r.choice(ks) if r.random() < .9 else f'\x1b[<{r.choice([0, 32])};{x};{y}M'
                t.send(k)
                if k == ESC: t.pump(.05)
            t.pump(.03)
            if i % 10 == 0:         # incremental drawing must equal a full redraw
                t.settle(); a = ([list(q) for q in t.scr], [list(q) for q in t.inv], t.shown and (t.y, t.x))
                os.kill(t.pid, signal.SIGWINCH); t.settle(); b = (t.scr, t.inv, t.shown and (t.y, t.x))
                for l, m in zip(a[0], b[0]): eq(l, m, f'seed {seed} step {i}')
                for y in range(t.rows): eq((y, a[1][y]), (y, b[1][y]), f'seed {seed} step {i} inverse, {a[0][y]}')
                eq(a[2:], b[2:], f'seed {seed} step {i} cursor')
            assert t.alive, f'seed {seed} step {i} died, status {os.waitpid(t.pid, 0)[1]}'
        t.keys(ESC, ESC); t.keys(QUIT); t.keys('n'); c = t.code(); eq(c, 0, f'seed {seed}')

only = sys.argv[2:]
bad = 0
for f in tests:
    if only and f.__name__ not in only: continue
    t0 = time.time()
    try: f(); print(f'{f.__name__}: ok ({time.time() - t0:.1f} s)')
    except AssertionError as e: bad += 1; print(f'{f.__name__}: FAILED line {e.__traceback__.tb_next.tb_lineno if e.__traceback__.tb_next else "?"}: {e}')
shutil.rmtree(D)
print('e2e:', 'ok' if not bad else f'{bad} failed')
sys.exit(bool(bad))
