#!/usr/bin/env python3
"""Deterministic ACP agent for hosh benchmarks. No model, no network.

Prompt commands (first word):
  stream N R   N tokens at R tokens/s (R=0: as fast as possible)
  big [R]      ~50 KB markdown reply with code fences, R chunks/s (default: as fast as possible)
  tools K      K tool calls, then a short reply
  anything else: replies "ok"
"""
import json, sys, time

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
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "fake-%d" % time.time_ns()}})
    elif meth == "session/prompt":
        sid = m["params"]["sessionId"]
        text = " ".join(p.get("text", "") for p in m["params"]["prompt"] if p.get("type") == "text").split()
        cmd = text[0] if text else ""
        if cmd == "stream":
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
