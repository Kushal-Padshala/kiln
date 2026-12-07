#!/usr/bin/env python3
"""kiln benchmark: drives the release binary inside tmux and reads KILN_TRACE marks.

    python3 bench/run.py [label] [--real]

Writes bench/results-<label>.md. Load tests use bench/fakeagent.py (deterministic,
no model). --real adds one short turn on each signed-in agent (claude, codex, agy)
for time-to-first-word and per-agent memory.
"""
import json, os, random, sqlite3, statistics as st, subprocess as sp, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(ROOT, "target/release/kiln")
FAKE = ["python3", os.path.join(ROOT, "bench/fakeagent.py")]
S = "hbench"
label = next((a for a in sys.argv[1:] if not a.startswith("-")), "now")
REAL = "--real" in sys.argv
rows = []


def row(name, value, note=""):
    rows.append((name, value, note))
    print(f"{name:34} {value:>16}  {note}", flush=True)


def sh(*a, **k):
    return sp.run(a, capture_output=True, text=True, **k).stdout


def tm(*a):
    sp.run(["tmux", *a], capture_output=True)


def keys(text):
    tm("send-keys", "-t", S, "-l", text)


def key(k):
    tm("send-keys", "-t", S, k)


def pct(xs, p):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(len(xs) * p))] if xs else float("nan")


def ms(us):
    return f"{us / 1000:.2f} ms"


# ------------------------------------------------------------------ fixtures
WORDS = "agent reads the file then writes a small patch and runs tests again before review".split()


def md_reply(r, n):
    out = []
    for i in range(n):
        out.append(" ".join(r.choice(WORDS) for _ in range(40)) + ".\n\n")
        if i % 3 == 0:
            out.append("```rust\nfn main() {\n    let x = vec![1, 2, 3];\n    println!(\"{:?}\", x);\n}\n```\n\n")
    return "".join(out)


def make_db(path, threads, blocks_each, big_blocks=0):
    """A realistic heavy user: `threads` threads, the most recent with `big_blocks` blocks."""
    r = random.Random(7)
    db = sqlite3.connect(path)
    db.executescript("""PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS threads(id INTEGER PRIMARY KEY, title TEXT, kind TEXT, acp_cmd TEXT, model TEXT,
            cwd TEXT, wt_branch TEXT, session TEXT, bili INTEGER, updated INTEGER);
        CREATE TABLE IF NOT EXISTS blocks(thread INTEGER, seq INTEGER, kind TEXT, a TEXT, b TEXT, c TEXT,
            PRIMARY KEY(thread, seq));""")
    now = int(time.time())
    for t in range(1, threads + 1):
        n = big_blocks if (t == threads and big_blocks) else blocks_each
        db.execute("INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?)",
                   (t, f"thread {t}", "fake", json.dumps(FAKE), None, ROOT, "master", None, 0, now - (threads - t) * 600))
        for s in range(n):
            k = s % 4
            if k == 0:
                v = ("user", " ".join(r.choice(WORDS) for _ in range(12)), "", "")
            elif k == 1:
                v = ("tool", "Read", f"src/file{s}.rs", "ok\n" + "line of output\n" * 6)
            else:
                v = ("assistant", md_reply(r, 3), "", "")
            db.execute("INSERT INTO blocks VALUES (?,?,?,?,?,?)", (t, s, *v))
    db.commit()
    db.close()


def fresh_dir(threads=0, blocks_each=0, big=0):
    d = tempfile.mkdtemp(prefix="kiln-bench-")
    with open(os.path.join(d, "agents.json"), "w") as f:
        json.dump({"fake": FAKE}, f)
    if threads:
        make_db(os.path.join(d, "kiln.db"), threads, blocks_each, big)
    return d


# ------------------------------------------------------------------ process helpers
def tree(pid):
    out, todo = [], [str(pid)]
    while todo:
        p = todo.pop()
        out.append(p)
        todo += sh("pgrep", "-P", p).split()
    return out


def rss_kb(pids):
    if not pids:
        return 0
    o = sh("ps", "-o", "rss=", "-p", ",".join(pids))
    return sum(int(x) for x in o.split())


def cpu_s(pids):
    o = sh("ps", "-o", "time=", "-p", ",".join(pids))
    tot = 0.0
    for t in o.split():
        m, s = t.split(":")[-2:]
        tot += int(m) * 60 + float(s)
    return tot


class Kiln:
    def __init__(self, data, w=120, h=40, extra=None):
        self.trace = os.path.join(data, "trace.txt")
        if os.path.exists(self.trace):
            os.remove(self.trace)
        env = f"KILN_DATA={data} KILN_TRACE={self.trace} " + " ".join(f"{k}={v}" for k, v in (extra or {}).items())
        tm("kill-session", "-t", S)
        tm("new-session", "-d", "-s", S, "-x", str(w), "-y", str(h), f"exec env {env} {BIN} {ROOT}")
        self.pid = None
        for _ in range(200):
            p = sh("tmux", "display", "-p", "-t", S, "#{pane_pid}").strip()
            if p and "kiln" in sh("ps", "-o", "comm=", "-p", p):
                self.pid = p
                break
            time.sleep(0.01)
        self.wait_mark("frame")

    def marks(self):
        # Trace is written at exit; while running we can't read it. Use quit() first.
        return self._marks

    def wait_mark(self, _name, t=0.4):
        time.sleep(t)

    def quit(self):
        key("End")
        for _ in range(4):
            key("C-u")
        keys("/quit")
        key("Enter")
        for _ in range(300):
            if not self.pid or not sh("ps", "-p", self.pid, "-o", "pid=").strip():
                break
            time.sleep(0.02)
        tm("kill-session", "-t", S)
        self._marks = []
        if os.path.exists(self.trace):
            for line in open(self.trace):
                t, n, v = line.split()
                self._marks.append((int(t), n, int(v)))
        return self._marks


QUIT_KEYS = 1 + 4 + len("/quit") + 1  # End, 4× C-u, /quit, Enter


def compute(marks, lo=0, hi=float("inf")):
    """Per-frame render time without the terminal write (draw_us minus push_us)."""
    d = [(t, v) for t, n, v in marks if n == "draw_us" and lo <= t <= hi]
    p = [v for t, n, v in marks if n == "push_us" and lo <= t <= hi]
    return [a[1] - b for a, b in zip(d, p)] if len(p) == len(d) else [v for _, v in d]


def after(marks, t0, name):
    return next((t for t, n, _ in marks if n == name and t >= t0), None)


def all_named(marks, name):
    return [(t, v) for t, n, v in marks if n == name]


def wait_screen(text, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        if text in sh("tmux", "capture-pane", "-p", "-t", S):
            return True
        time.sleep(0.05)
    return False


def screen():
    return sh("tmux", "capture-pane", "-p", "-t", S)


def wait_idle(h, timeout=60):
    """Until the focused fake thread finishes (no working spinner in header band)."""
    time.sleep(0.3)
    end = time.time() + timeout
    last, same = None, 0
    while time.time() < end:
        s = screen()
        same = same + 1 if s == last else 0
        last = s
        if same >= 6:
            return
        time.sleep(0.1)


# ------------------------------------------------------------------ benches
def cold_start(runs=15):
    print("\n## startup")
    for name, (threads, each, big) in {"cold start (empty)": (0, 0, 0),
                                        "relaunch (40 threads, 7.5k blocks)": (40, 100, 3600)}.items():
        d = fresh_dir(threads, each, big)
        wall, first, inner = [], [], {}
        for _ in range(runs):
            tr = os.path.join(d, "trace.txt")
            done = os.path.join(d, "done")
            if os.path.exists(done):
                os.remove(done)
            t0 = time.perf_counter()
            tm("kill-session", "-t", S)
            tm("new-session", "-d", "-s", S, "-x", "120", "-y", "40",
               f"env KILN_DATA={d} KILN_TRACE={tr} KILN_EXIT_AFTER_FIRST_FRAME=1 {BIN} {ROOT}; touch {done}")
            while not os.path.exists(done):
                time.sleep(0.002)
            wall.append((time.perf_counter() - t0) * 1e6)
            m = [(int(a), b, int(c)) for a, b, c in (l.split() for l in open(tr))]
            fr = after(m, 0, "frame")
            first.append(fr)
            for t, n, _ in m:
                if n.startswith("init."):
                    inner.setdefault(n, []).append(t)
        row(f"{name}: first frame", ms(st.median(first)), "median, process start → frame on the tty")
        prev = 0
        for n in ["init.store", "init.app", "init.term", "init.kbd"]:
            v = st.median(inner[n])
            row(f"  {n}", ms(v - prev), "")
            prev = v
        row(f"  wall incl. exit + tmux", ms(st.median(wall)), "")
    tm("kill-session", "-t", S)


def new_thread_and_ttft():
    print("\n## new thread / first word (fake agent: python, no model)")
    d = fresh_dir()
    h = Kiln(d)
    keys("/new fake")
    key("Enter")
    time.sleep(1.0)
    keys("stream 50 0")
    key("Enter")
    wait_idle(h)
    m = h.quit()
    spawn = all_named(m, "spawn")[0][0]
    ready = after(m, spawn, "ready")
    send = all_named(m, "send")[0][0]
    keyt = max(t for t, n, _ in m if n == "key" and t <= send)
    stdin = after(m, send, "stdin")
    delta = after(m, send, "delta")
    fr = after(m, delta, "frame")
    saved = after(m, send, "saved")
    row("new thread → agent ready", ms(ready - spawn), "spawn + initialize + session/new (python agent)")
    row("enter → prompt on agent stdin", ms(stdin - keyt), "kiln overhead before the agent sees it")
    row("  of which sqlite save", ms(saved - send), "sync, on the UI thread")
    row("first token → on screen", ms(fr - delta), "kiln overhead after the agent answers")
    row("enter → first word (fake)", ms(fr - keyt), "")


def typing(load_threads=0):
    d = fresh_dir()
    h = Kiln(d)
    if not load_threads:
        # A fresh data dir opens on the welcome list; type into a room, not into it.
        keys("/new fake")
        key("Enter")
        time.sleep(0.6)
    for i in range(load_threads):
        keys("/new fake")
        key("Enter")
        time.sleep(0.6)
        keys("stream 6000 300")
        key("Enter")
        time.sleep(0.2)
    if load_threads:
        time.sleep(1.0)
    t_start = time.time()
    text = "the quick brown fox jumps over the lazy dog "
    for c in text * 2:
        keys(c)
        time.sleep(0.02)
    rss = rss_kb([h.pid])
    treerss = rss_kb(tree(h.pid))
    c0, t0 = cpu_s([h.pid]), time.time()
    time.sleep(3)
    cpu = (cpu_s([h.pid]) - c0) / (time.time() - t0) * 100
    m = h.quit()
    # Only the typed keys count. Setup keys land while new rooms glide in, and
    # tmux 3.8 holds a pane's output for ~270 ms when send-keys arrives during heavy
    # output (a plain python writer shows the same), which says nothing about kiln.
    # The last QUIT_KEYS key marks are quit()'s; the TYPED before them are ours.
    typed = len(text * 2)
    keyts = [t for t, n, _ in m if n == "key"][-(typed + QUIT_KEYS):-QUIT_KEYS]
    lat, frames = [], []
    for t in keyts:
        f = after(m, t, "frame")
        if f:
            lat.append(f - t)
    draws = [v for t, n, v in m if n == "draw_us"]
    fbytes = [v for t, n, v in m if n == "frame"]
    tag = f"under load ({load_threads} agents streaming 300 tok/s)" if load_threads else "idle"
    print(f"\n## typing {tag}")
    row(f"key → frame p50 {tag}", ms(pct(lat, .5)), f"n={len(lat)}")
    row(f"key → frame p99 {tag}", ms(pct(lat, .99)), "")
    row(f"draw p50 / p99 {tag}", f"{pct(draws, .5)} / {pct(draws, .99)} µs", "render + terminal write")
    ren = compute(m)
    row(f"render p50 / p99 {tag}", f"{pct(ren, .5)} / {pct(ren, .99)} µs", "kiln's own CPU per frame")
    row(f"bytes per frame p50 {tag}", f"{pct(fbytes, .5)} B", "")
    if load_threads:
        row(f"kiln CPU {tag}", f"{cpu:.1f} %", "")
        row(f"kiln RSS {tag}", f"{rss / 1024:.1f} MB", f"tree {treerss / 1024:.1f} MB")
        secs = (m[-1][0] - m[0][0]) / 1e6
        row(f"frames/s {tag}", f"{len(draws) / secs:.0f}", "coalesced; cap 120")


def streaming():
    print("\n## streaming (fake agent: 20k tokens flat out, then 50 KB markdown at ~12 KB/s)")
    d = fresh_dir()
    h = Kiln(d)
    keys("/new fake")
    key("Enter")
    time.sleep(0.8)
    keys("stream 20000 0")
    key("Enter")
    wait_idle(h, 120)
    keys("big 500")
    key("Enter")
    wait_idle(h, 120)
    m = h.quit()
    sends = all_named(m, "send")
    dones = all_named(m, "done")
    for (s, _), (e, _), name in zip(sends, dones, ["20k tokens", "50 KB markdown"]):
        deltas = [(t, v) for t, v in all_named(m, "delta") if s <= t <= e]
        draws = compute(m, s, e)
        secs = (e - deltas[0][0]) / 1e6
        row(f"{name}: kiln ingest", f"{len(deltas) / secs:,.0f} chunks/s", f"{sum(v for _, v in deltas) / secs / 1024:.0f} KB/s")
        row(f"{name}: render p50 / max", f"{pct(draws, .5)} / {max(draws)} µs", f"{len(draws)} frames")
        q = max(1, len(draws) // 5)
        if len(draws) >= 5:
            row(f"{name}: render first vs last fifth", f"{st.median(draws[:q]):.0f} → {st.median(draws[-q:]):.0f} µs",
                "flat = linear; growing = re-rendering whole reply")


def long_thread():
    print("\n## long thread (3,600 blocks)")
    d = fresh_dir(1, 0, 3600)
    h = Kiln(d, 120, 40)
    rss0 = rss_kb([h.pid])
    c0 = cpu_s([h.pid])
    for _ in range(100):
        key("PageUp")
        time.sleep(0.01)
    time.sleep(0.5)
    for w in (80, 160, 100, 140, 120):
        tm("resize-window", "-t", S, "-x", str(w), "-y", "40")
        time.sleep(0.15)
    time.sleep(0.5)
    c1 = cpu_s([h.pid])
    rss1 = rss_kb([h.pid])
    m = h.quit()
    draws = compute(m)
    row("scroll 100 pages + 5 resizes: CPU", f"{(c1 - c0) * 1000:.0f} ms", "total")
    row("render p50 / p99 / max", f"{pct(draws, .5)} / {pct(draws, .99)} / {max(draws)} µs", f"{len(draws)} frames")
    row("kiln RSS before / after scroll", f"{rss0 / 1024:.1f} / {rss1 / 1024:.1f} MB", "")


def at_rest():
    print("\n## at rest")
    d = fresh_dir(40, 100, 3600)
    h = Kiln(d)
    time.sleep(1.5)
    rss = rss_kb([h.pid])
    c0, t0 = cpu_s([h.pid]), time.time()
    time.sleep(10)
    cpu = (cpu_s([h.pid]) - c0) / (time.time() - t0) * 100
    row("idle CPU (40 threads loaded)", f"{cpu:.2f} %", "10 s window")
    row("kiln RSS (40 threads loaded)", f"{rss / 1024:.1f} MB", "")
    h.quit()
    d = fresh_dir()
    h = Kiln(d)
    time.sleep(0.5)
    row("kiln RSS (empty)", f"{rss_kb([h.pid]) / 1024:.1f} MB", "")
    n = 8
    for i in range(n):
        keys("/new fake")
        key("Enter")
        time.sleep(0.5)
    time.sleep(1)
    pids = tree(h.pid)
    row(f"kiln RSS with {n} idle agents", f"{rss_kb([h.pid]) / 1024:.1f} MB",
        f"tree {rss_kb(pids) / 1024:.1f} MB ({len(pids) - 1} child procs)")
    # Per pid, so an agent kiln reaps mid-window doesn't subtract its whole lifetime.
    c0, t0 = {p: cpu_s([p]) for p in pids}, time.time()
    time.sleep(5)
    live = [p for p in pids if sh("ps", "-p", p, "-o", "pid=").strip()]
    used = sum(cpu_s([p]) - c0[p] for p in live)
    row(f"idle CPU with {n} idle agents (tree)", f"{used / (time.time() - t0) * 100:.2f} %", f"{len(live) - 1} agents still up")
    h.quit()


def real_agents():
    print("\n## real agents (one short turn each; model time is the agent's, not kiln's)")
    for kind in ["claude", "codex", "agy"]:
        d = fresh_dir()
        h = Kiln(d)
        keys(f"/new {kind}")
        key("Enter")
        time.sleep(0.2)
        keys("reply with just the word hi")
        key("Enter")
        t0 = time.time()
        wait_screen("hi", 5)
        time.sleep(1)
        # wait for turn end: settled screen
        wait_idle(h, 90)
        pids = tree(h.pid)
        busy_rss = rss_kb(pids)
        c0, ts = cpu_s(pids), time.time()
        time.sleep(5)
        idle_cpu = (cpu_s(pids) - c0) / (time.time() - ts) * 100
        idle_rss = rss_kb(pids)
        m = h.quit()
        spawn = all_named(m, "spawn")[0][0]
        ready = after(m, spawn, "ready")
        send = all_named(m, "send")[0][0]
        delta = after(m, send, "delta")
        fr = after(m, delta, "frame") if delta else None
        row(f"{kind}: spawn → ready", ms(ready - spawn) if ready else "-", "agent's own startup")
        row(f"{kind}: enter → first word", ms(fr - send) if fr else "-", "mostly model latency")
        row(f"{kind}: first token → screen", ms(fr - delta) if fr else "-", "kiln")
        row(f"{kind}: tree RSS idle", f"{idle_rss / 1024:.0f} MB", f"kiln + agent processes ({len(pids) - 1})")
        row(f"{kind}: tree CPU idle", f"{idle_cpu:.2f} %", "")


if __name__ == "__main__":
    sh("cargo", "build", "--release", cwd=ROOT)
    row("binary size", f"{os.path.getsize(BIN) / 1e6:.1f} MB", "")
    cold_start()
    new_thread_and_ttft()
    typing(0)
    typing(3)
    streaming()
    long_thread()
    at_rest()
    if REAL:
        real_agents()
    out = os.path.join(ROOT, f"bench/results-{label}.md")
    with open(out, "w") as f:
        f.write(f"# kiln bench — {label}\n\n{time.strftime('%Y-%m-%d %H:%M')} · {sh('uname', '-m').strip()} · "
                f"{sh('sysctl', '-n', 'machdep.cpu.brand_string').strip()}\n\n| metric | value | note |\n|---|---|---|\n")
        for r in rows:
            f.write(f"| {r[0].strip()} | {r[1]} | {r[2]} |\n")
    print("\nwrote", out)
