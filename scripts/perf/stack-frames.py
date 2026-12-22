#!/usr/bin/env python3
"""Prints a binary's largest stack frames, read from each function's prologue (arm64 and x86-64).

usage: stack-frames.py <binary> [count]   (needs LLVM objdump; names show when the binary has symbols)
"""
import re
import subprocess
import sys
from collections import deque

IMM = r"(0x[0-9a-f]+|\d+)"
LABEL = re.compile(r"^[0-9a-f]+ <(.+)>:$")


def imm(text):
    m = re.search(r"#" + IMM + r"(, lsl #12)?", text.split(";")[0])
    return int(m.group(1), 0) << (12 if m.group(2) else 0)


def frames(lines):
    """One frame per prologue. x86-64: `sub rsp, N`, or `mov eax, N; call __chkstk; sub rsp, rax`.
    arm64: a probe loop from `sub x9, sp, #N` to its `b.ne`, then the `sub sp` of the rest."""
    name, size, probe_lines, since, recent = "?", 0, 0, 0, deque(maxlen=3)
    for line in lines:
        label = LABEL.match(line)
        since += 1
        probe_lines = 0 if label else probe_lines
        if size and not probe_lines and (label or since > 6):
            yield size, name
            size = 0
        name = label.group(1) if label else name
        if re.search(r"\bsub\s+x9, sp, #", line):
            size, probe_lines, since = size + imm(line), 8, 0
        elif probe_lines:
            probe_lines = 0 if "b.ne" in line else probe_lines - 1
        elif re.search(r"\bsub\s+sp, sp, #", line):
            size, since = size + imm(line), 0
        elif m := re.search(r"\bsub\s+rsp, " + IMM + r"\b", line):
            yield int(m.group(1), 0), name
        elif re.search(r"\bsub\s+rsp, rax", line):
            moves = [m for l in recent if (m := re.search(r"\bmov\s+eax, " + IMM, l))]
            if moves:
                yield int(moves[-1].group(1), 0), name
        recent.append(line)
    if size:
        yield size, name


def main():
    binary, count = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 25
    dis = subprocess.run(
        ["objdump", "-d", "--no-show-raw-insn", "--x86-asm-syntax=intel", binary],
        capture_output=True, text=True, check=True,
    ).stdout.splitlines()
    top = sorted(frames(dis), key=lambda f: f[0], reverse=True)[:count]
    names = subprocess.run(
        ["c++filt"], input="\n".join(n or "?" for _, n in top), capture_output=True, text=True
    ).stdout.splitlines()
    for (size, _), name in zip(top, names):
        print(f"{size:>9}  {re.sub(r'::h[0-9a-f]{16}$', '', name)[:180]}")


main()
