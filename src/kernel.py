"""kiln's Python kernel: one persistent namespace per room, driven over stdio.

Protocol: one JSON object per line in ({"id", "code"}), one per line out
({"id", "out", "error"}). Variables live until the room is closed or kiln quits.
Inspired by Unharnessed's runtime (MIT); written from scratch for kiln.
"""
import ast, asyncio, io, json, os, signal, subprocess, sys, threading, time, traceback, contextlib

CAP = 20_000
proto = os.fdopen(os.dup(1), "w", buffering=1)
os.dup2(2, 1)  # stray writes to fd 1 (os.system) must not corrupt the protocol


class Result:
    def __init__(self, cmd, code, output, secs):
        self.command, self.exit_code, self.output, self.duration = cmd, code, output, secs

    @property
    def ok(self):
        return self.exit_code == 0

    def __repr__(self):
        return f"Result(exit_code={self.exit_code}, {self.duration:.1f}s, output={len(self.output)} chars)\n{_clip(self.output, 4000)}"


class Bash:
    """A shell command running in the background. await it, or poll/tail/kill it."""

    def __init__(self, cmd, timeout=600, cwd=None):
        self.command, self._buf, self._t0 = cmd, [], time.time()
        self._p = subprocess.Popen(cmd, shell=True, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, start_new_session=True)
        self.pid = self._p.pid
        self._done = threading.Event()
        threading.Thread(target=self._pump, daemon=True).start()
        if timeout:
            t = threading.Timer(timeout, lambda: self.running and self.kill())
            t.daemon = True
            t.start()
        _live.add(self)

    def _pump(self):
        for chunk in iter(lambda: self._p.stdout.read1(65536), b""):
            self._buf.append(chunk.decode("utf-8", "replace"))
        self._p.wait()
        self._done.set()
        _live.discard(self)

    @property
    def running(self):
        return not self._done.is_set()

    def output(self):
        return "".join(self._buf)

    def tail(self, n=20):
        return "\n".join(self.output().splitlines()[-n:])

    def poll(self):
        return None if self.running else self._result()

    def kill(self):
        with contextlib.suppress(ProcessLookupError):
            os.killpg(self.pid, signal.SIGKILL)

    def wait(self):
        self._done.wait()
        return self._result()

    def _result(self):
        return Result(self.command, self._p.returncode, self.output(), time.time() - self._t0)

    def __await__(self):
        return asyncio.get_running_loop().run_in_executor(None, self.wait).__await__()

    def __repr__(self):
        state = "running" if self.running else f"exit {self._p.returncode}"
        return f"Bash(pid={self.pid}, {state}, {time.time() - self._t0:.1f}s, {self.command!r})"


_live = set()


def bash(command, timeout=600, cwd=None):
    """Start a shell command in the background and return its handle at once."""
    return Bash(command, timeout, cwd)


def sh(command, timeout=600, cwd=None):
    """Run a shell command to the end and return its Result."""
    return Bash(command, timeout, cwd).wait()


def read(path, start=1, end=None):
    """A file's lines, numbered, from start to end (1-based, inclusive)."""
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = f.read().splitlines()
    end = end or len(lines)
    return "\n".join(f"{i:>5}  {l}" for i, l in enumerate(lines[start - 1:end], start))


def write(path, text):
    """Replace a file's whole contents (creating folders as needed)."""
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    return f"wrote {len(text)} chars to {path}"


def edit(path, old, new, count=1):
    """Replace exact text in a file; fails if `old` isn't there exactly `count` times."""
    with open(path, encoding="utf-8") as f:
        s = f.read()
    n = s.count(old)
    if n != count:
        raise ValueError(f"{path}: expected {count} match(es) of old text, found {n}")
    with open(path, "w", encoding="utf-8") as f:
        f.write(s.replace(old, new))
    return f"edited {path}"


def _clip(s, cap=CAP):
    if len(s) <= cap:
        return s
    half = cap // 2
    return f"{s[:half]}\n… {len(s) - cap} chars cut (keep big output in a variable) …\n{s[-half:]}"


ns = {"__name__": "__main__", "bash": bash, "sh": sh, "read": read, "write": write, "edit": edit,
      "Bash": Bash, "Result": Result, "asyncio": asyncio}
_busy = False


def _sigint(*_):
    if _busy:
        raise KeyboardInterrupt


signal.signal(signal.SIGINT, _sigint)
loop = asyncio.new_event_loop()
asyncio.set_event_loop(loop)


def run(code, out):
    tree = ast.parse(code, "<cell>", "exec")
    last = None
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        last = ast.Expression(tree.body.pop().value)
    flags = ast.PyCF_ALLOW_TOP_LEVEL_AWAIT
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        for node, mode in ((ast.Module(tree.body, []), "exec"), (last, "eval")):
            if node is None:
                continue
            c = compile(node, "<cell>", mode, flags=flags)
            r = eval(c, ns)
            if asyncio.iscoroutine(r):
                r = loop.run_until_complete(r)
            if mode == "eval" and r is not None:
                ns["_"] = r
                print(repr(r))
    return out.getvalue()


for line in sys.stdin:
    try:
        req = json.loads(line)
    except ValueError:
        continue
    rid, err, out = req.get("id"), False, io.StringIO()
    try:
        _busy = True
        run(req.get("code", ""), out)
    except KeyboardInterrupt:
        out.write("interrupted"); err = True
    except BaseException:
        out.write(traceback.format_exc(limit=-1)); err = True
    _busy = False
    text = out.getvalue()
    proto.write(json.dumps({"id": rid, "out": _clip(text) or "(no output)", "error": err}) + "\n")

for h in list(_live):
    h.kill()
