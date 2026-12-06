#!/usr/bin/env python3
"""Deterministic ACP agent for kiln benchmarks. No model, no network.

Prompt commands (first word):
  stream N R   N tokens at R tokens/s (R=0: as fast as possible)
  big [R]      ~50 KB markdown reply with code fences, R chunks/s (default: as fast as possible)
  tools K      K tool calls, then a short reply
  work K       a long thought, K tool calls (mcp-style titles), a thought, a reply
  code         a short reply with two fenced code blocks
  plan         sends an ACP plan, advancing one step at a time
  ask          asks permission for a command, then replies with the answer
  anything else: replies "ok"
"""
import json, os, sys, time

out = sys.stdout
def send(o):
    out.write(json.dumps(o) + "\n"); out.flush()
def chunk(sid, text):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid,
          "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})

WORDS = "the quick agent reads a file then writes a patch and runs the tests again".split()
def big_reply():
    parts = []
    for i in range(60):
        parts.append(f"## Section {i}\n\nThis paragraph explains step {i} with **bold**, `code` and a [link](https://x.y). " * 3 + "\n\n")
        parts.append("```rust\n" + "".join(f"fn f{i}_{j}(x: u32) -> u32 {{ x * {j} + 1 }} // {j}\n" for j in range(8)) + "```\n\n")
    return "".join(parts)

for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    mid, meth = m.get("id"), m.get("method")
    if meth == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": False, "promptCapabilities": {"image": True}}, "authMethods": []}})
    elif meth == "session/new":
        # kiln's own MCP server carries the socket and room; keep them for cards.
        for srv in m.get("params", {}).get("mcpServers", []):
            for e in srv.get("env", []):
                if e.get("name") in ("KILN_SOCK", "KILN_ROOM"):
                    os.environ[e["name"]] = e["value"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "fake-%d" % time.time_ns()}})
    elif meth == "session/prompt":
        sid = m["params"]["sessionId"]
        full = " ".join(p.get("text", "") for p in m["params"]["prompt"] if p.get("type") == "text")
        # kiln may put standing instructions first, separated by a rule.
        full = full.split("\n\n---\n\n")[-1]
        text = full.split()
        cmd = text[0] if text else ""
        if "Goal:" in full:
            # Goal turns: count them in the room's folder; `saymet` claims done on turn 2.
            n = int(open("goalcount").read()) + 1 if os.path.exists("goalcount") else 1
            open("goalcount", "w").write(str(n))
            cmd = "goal"
        if "Scheduled check" in full:
            # Standing job: `quiet` jobs find nothing; `card` jobs ask over kiln's socket.
            if "card" in full and "still waiting" not in full and os.environ.get("KILN_SOCK"):
                import socket
                c = socket.socket(socket.AF_UNIX)
                c.connect(os.environ["KILN_SOCK"])
                req = {"op": "card", "room": int(os.environ.get("KILN_ROOM", "0")),
                       "question": "Merge the dependabot bump for serde?",
                       "facts": ["tests pass on the branch", "1 file, 2 lines", "no breaking notes"],
                       "recommend": "merge it"}
                c.sendall((json.dumps(req) + "\n").encode())
                reply = c.makefile().readline()
                c.close()
                chunk(sid, "Posted a card. " + reply.strip()[:80])
            else:
                chunk(sid, "NOTHING")
            cmd = "done"
        elif "answered your card" in full:
            chunk(sid, "Got it: " + full.split("answered your card")[-1].strip()[:120])
            cmd = "done"
        if cmd == "done":
            pass
        elif cmd == "stream":
            n = int(text[1]) if len(text) > 1 else 500
            rate = float(text[2]) if len(text) > 2 else 0
            for i in range(n):
                chunk(sid, WORDS[i % len(WORDS)] + (" " if i % 12 else ".\n\n"))
                if rate:
                    time.sleep(1 / rate)
        elif cmd == "big":
            s = big_reply()
            rate = float(text[1]) if len(text) > 1 else 0
            for i in range(0, len(s), 24):
                chunk(sid, s[i:i + 24])
                if rate:
                    time.sleep(1 / rate)
        elif cmd == "plan":
            steps = ["read the code", "write the patch", "run the tests", "summarize"]
            for k in range(len(steps) + 1):
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "plan", "entries": [{"content": s, "priority": "medium",
                    "status": "completed" if j < k else ("in_progress" if j == k else "pending")}
                    for j, s in enumerate(steps)]}}})
                time.sleep(0.3)
            chunk(sid, "planned")
        elif cmd == "goal":
            if "slow" in full:
                time.sleep(3)
            chunk(sid, f"goal turn {n}" + ("\n\nGOAL MET" if "saymet" in full and n >= 2 else ""))
        elif cmd == "code":
            chunk(sid, "First:\n\n```sh\necho one\n```\n\nSecond:\n\n```python\nprint('two')\nprint('three')\n```\n\ndone")
        elif cmd == "rich":
            md = ("## What changed\n\nThe loader now **retries** once, then gives up with a clear error. "
                  "Three files moved:\n\n- `src/load.rs` keeps the retry\n- `src/error.rs` gains `LoadFailed`\n"
                  "- `tests/load.rs` covers both paths\n\n### Try it\n\n```rust\nfn load(p: &Path) -> Result<Doc> {\n"
                  "    retry(1, || read(p)).map_err(LoadFailed::from)\n}\n```\n\n"
                  "> Note: the retry waits 200 ms, which only matters on network drives.\n\n"
                  "1. Run `cargo test load`\n2. Open a missing file and read the message\n\nThat's it.")
            for i in range(0, len(md), 40):
                chunk(sid, md[i:i + 40])
        elif cmd == "ask":
            send({"jsonrpc": "2.0", "id": "perm1", "method": "session/request_permission", "params": {
                "sessionId": sid, "toolCall": {"toolCallId": "p1", "title": "Run rm -rf build", "rawInput": {"command": "rm -rf build"}},
                "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                            {"optionId": "always", "name": "Always", "kind": "allow_always"},
                            {"optionId": "deny", "name": "Deny", "kind": "reject_once"}]}})
            got = "?"
            for l2 in sys.stdin:
                r = json.loads(l2)
                if r.get("id") == "perm1":
                    o = r.get("result", {}).get("outcome", {})
                    got = o.get("optionId") or o.get("outcome", "?")
                    break
            chunk(sid, "answer: " + got)
        elif cmd == "work":
            def thought(t):
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": t}}}})
            thought("I should map the project before changing anything. " * 6 + "\n\nStart with the entry point, then the store, then the UI layer.")
            verbs = ["read", "read", "grep", "read", "ls", "glob"]
            for i in range(int(text[1]) if len(text) > 1 else 8):
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "tool_call", "toolCallId": f"w{i}", "title": f"run mcp kiln {verbs[i % len(verbs)]}", "status": "completed",
                    "rawInput": {"path": f"src/file{i}.rs"},
                    "content": [{"type": "content", "content": {"type": "text", "text": "line\n" * 3}}]}}})
            thought("The harness bridges MCP tools over a unix socket; the kernel holds python state between calls.")
            chunk(sid, "Here is how it fits together.")
        elif cmd == "tools":
            for i in range(int(text[1]) if len(text) > 1 else 5):
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "tool_call", "toolCallId": f"t{i}", "title": "Read", "status": "completed",
                    "rawInput": {"path": f"src/file{i}.rs"},
                    "content": [{"type": "content", "content": {"type": "text", "text": "line\n" * 5}}]}}})
            chunk(sid, "done")
        else:
            chunk(sid, "ok")
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
