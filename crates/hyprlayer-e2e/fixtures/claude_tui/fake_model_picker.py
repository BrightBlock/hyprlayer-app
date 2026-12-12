import os, sys, threading, queue, time, tty
log_path, stalls = sys.argv[1], [float(s) for s in sys.argv[2].split(",") if s]
start = int(sys.argv[3])
BASE = [("Default (recommended)", "Opus 5.5 · Best for everyday, complex tasks"),
        ("Opus 5.5", "For complex work and everyday tasks"),
        ("Fable 5.2", "For your toughest challenges"),
        ("Sonnet 5.5", "Most efficient for simpler tasks"),
        ("Haiku 5.5", "Fastest for quick answers")]
MORE = [("Fable 5.1", "Most capable"), ("Haiku 4.5", "Fastest for quick answers"),
        ("Sonnet 5", "Efficient for routine tasks"), ("Opus 5", "Best for everyday, complex tasks")]
state = {"open": False, "cursor": start}
def items():
    return [m[0] for m in BASE] + ["<more>"] + ([m[0] for m in MORE] if state["open"] else [])
def paint():
    lines = ["", "─" * 100, "  Select model", "  Your pick is the default for new sessions. For other models, use --model.", ""]
    n = 0
    for i, name in enumerate(items()):
        lit = "❯ " if i == state["cursor"] else "  "
        if name == "<more>":
            lines.append(f"  {lit}{'▾' if state['open'] else '▸'}   More models")
            continue
        n += 1
        hint = dict(BASE + MORE)[name]
        lines.append(f"  {lit}{(str(n) + '.').ljust(4)}{name.ljust(25)}{hint}")
    lines += ["", "  Use /fast to turn on fast mode (Opus 5.5).", ""]
    if items()[state["cursor"]] == "<more>":
        lines.append("  ↑/↓ to navigate · enter to " + ("collapse" if state["open"] else "expand") + " · esc to cancel")
    else:
        lines.append("  s to use this session only · enter to save · esc to cancel")
    sys.stdout.write("\x1b[H\x1b[2J" + "\r\n".join(lines))
    sys.stdout.flush()
def log(s):
    with open(log_path, "a") as f:
        f.write(s + "\n")
tty.setraw(0)
q = queue.Queue()
def reader():
    buf = b""
    while True:
        buf += os.read(0, 64)
        while buf:
            if buf.startswith(b"\x1b[") and len(buf) >= 3:
                q.put(buf[:3]); buf = buf[3:]
            elif buf.startswith(b"\x1b") and len(buf) < 3:
                time.sleep(0.01)
                if len(buf) == 1: q.put(buf); buf = b""
                break
            else:
                q.put(buf[:1]); buf = buf[1:]
threading.Thread(target=reader, daemon=True).start()
paint()
i = 0
while True:
    key = q.get()
    if i < len(stalls): time.sleep(stalls[i])
    i += 1
    n = len(items())
    name = items()[state["cursor"]]
    if key == b"\x1b[B":
        if state["cursor"] == n - 1: log("WRAP down")
        state["cursor"] = (state["cursor"] + 1) % n
    elif key == b"\x1b[A":
        if state["cursor"] == 0: log("WRAP up")
        state["cursor"] = (state["cursor"] - 1) % n
    elif key == b"\r":
        log(f"ENTER on {name}")
        if name == "<more>": state["open"] = not state["open"]
    else:
        log(f"KEY {key!r} on {name}")
    paint()
