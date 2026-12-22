#!/usr/bin/env python3
"""Tiny fake stdio MCP server used by the mcp-share integration tests."""
import json, os, subprocess, sys, threading

lock = threading.Lock()
stats = {"pid": os.getpid(), "initialize": 0, "initialized": 0, "cancelled": [], "ids": [], "roots_changed": 0}
pending_srv = {}   # our request id -> client request id awaiting a tool result
next_srv = [100]

def send(obj):
    with lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def result(i, r):
    send({"jsonrpc": "2.0", "id": i, "result": r})

def text(i, t):
    result(i, {"content": [{"type": "text", "text": t}]})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    m = json.loads(line)
    meth, i = m.get("method"), m.get("id")
    if meth is None and i in pending_srv:          # client answered our server->client request
        text(pending_srv.pop(i), json.dumps(m.get("result")))
        continue
    if i is not None:
        stats["ids"].append(i)
    if meth == "initialize":
        stats["initialize"] += 1
        marker = os.environ.get("FAKE_HANG_INIT_ONCE")
        if marker and not os.path.exists(marker):
            open(marker, "w").close()
            continue
        result(i, {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {"listChanged": True}},
                   "serverInfo": {"name": "fake", "version": "1"}})
    elif meth == "notifications/initialized":
        stats["initialized"] += 1
    elif meth == "notifications/roots/list_changed":
        stats["roots_changed"] += 1
    elif meth == "notifications/cancelled":
        stats["cancelled"].append(m["params"]["requestId"])
    elif meth == "tools/list":
        result(i, {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]})
    elif meth == "tools/call":
        name, args = m["params"]["name"], m["params"].get("arguments", {})
        tok = m["params"].get("_meta", {}).get("progressToken")
        if name == "echo":
            text(i, json.dumps(args))
        elif name == "stats":
            text(i, json.dumps(stats))
        elif name == "notify":
            send({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
            text(i, "ok")
        elif name == "progress":
            for k in range(3):
                send({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": tok, "progress": k, "total": 3}})
            text(i, "done:" + str(tok))
        elif name == "ask_roots":
            sid = next_srv[0]; next_srv[0] += 1
            pending_srv[sid] = i
            send({"jsonrpc": "2.0", "id": sid, "method": "roots/list"})
        elif name == "hang":
            pass  # never answers
        elif name == "die_orphan":   # exit, leaving a grandchild holding stdout open
            subprocess.Popen(["sleep", "30"])
            os._exit(3)
        elif name == "flood":
            for _ in range(args["count"]):
                send({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "x" * 65536}})
            text(i, "flooded")
        elif name == "die":
            os._exit(3)
    elif i is not None:
        send({"jsonrpc": "2.0", "id": i, "error": {"code": -32601, "message": "nope"}})
