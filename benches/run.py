#!/usr/bin/env python3
"""Benchmark hrust against rustc -O, CPython and Lua.

usage: python3 benches/run.py path/to/hrust [runs] > report.md
Every benchmark is run `runs` times (default 5); the median wall time is reported.
hrust output is checked against the rustc build of the same file.
"""
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BENCHES = ["hello", "fib", "loop", "strings", "hashmap", "sort", "structs", "closures"]


def timed(cmd, runs):
    times = []
    out = None
    for _ in range(runs):
        t0 = time.perf_counter()
        r = subprocess.run(cmd, capture_output=True)
        times.append((time.perf_counter() - t0) * 1000.0)
        if r.returncode != 0:
            raise RuntimeError(f"{cmd} failed: {r.stderr.decode()[:500]}")
        out = r.stdout
    return statistics.median(times), out


def cpu_name():
    try:
        if sys.platform == "darwin":
            return subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
        with open("/proc/cpuinfo") as f:
            for line in f:
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


RUNTIMES = [
    # (column, binary candidates, file extension, JIT?, version flag)
    ("CPython", ["python3"], ".py", False, "--version"),
    ("Lua", ["lua5.4", "lua"], ".lua", False, "-v"),
    ("QuickJS", ["qjs", "quickjs"], ".js", False, "-h"),
    ("Node.js", ["node"], ".js", True, "--version"),
]


def version(binary, flag):
    try:
        r = subprocess.run([binary, flag], capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return binary
    out = (r.stdout or r.stderr).strip().splitlines()
    return out[0][:60] if out else binary


def main():
    hrust = os.path.abspath(sys.argv[1])
    runs = int(sys.argv[2]) if len(sys.argv) > 2 else 5
    tmp = tempfile.mkdtemp()
    found = []
    flags = {}
    for col, cands, ext, jit, vflag in RUNTIMES:
        b = next((shutil.which(c) for c in cands if shutil.which(c)), None)
        if b:
            found.append((col, b, ext, jit))
            flags[col] = vflag
    rows = []
    for b in BENCHES:
        src = os.path.join(HERE, b + ".hrs")
        rs = os.path.join(tmp, b + ".rs")
        shutil.copy(src, rs)
        exe = os.path.join(tmp, b)
        subprocess.run(["rustc", "--edition", "2021", "-O", "-o", exe, rs], check=True, capture_output=True)
        t_rs, out_rs = timed([exe], runs)
        t_h, out_h = timed([hrust, "run", src], runs)
        if out_h != out_rs:
            raise RuntimeError(f"{b}: hrust output differs from rustc")
        cells = []
        for col, binary, ext, jit in found:
            f = os.path.join(HERE, b + ext)
            if not os.path.exists(f):
                cells.append(None)
                continue
            t, out = timed([binary, f], runs)
            cells.append(t if out == out_rs else ("mismatch", t))
        rows.append((b, t_rs, t_h, cells))

    def fmt(x):
        if x is None:
            return "—"
        if isinstance(x, tuple):
            return f"{x[1]:.0f} (output differs!)"
        return f"{x:.0f}"

    print(f"Hardware: {cpu_name()}, {os.cpu_count()} cpus, {platform.system()} {platform.machine()}")
    vers = [subprocess.run(["rustc", "--version"], capture_output=True, text=True).stdout.strip()]
    vers += [f"{col}: {version(binary, flags[col])}" for col, binary, _, _ in found]
    print("Runtimes: " + "; ".join(vers) + ".")
    print(f"Median of {runs} runs, wall time in ms including process start. Every program's output is checked against the rustc build.")
    print("Interpreters: hrust, " + ", ".join(c for c, _, _, j in found if not j) + ". JIT: " + (", ".join(c for c, _, _, j in found if j) or "none") + ".")
    print()
    head = ["bench", "rustc -O (native)", "**hrust** (interp.)"] + [f"{c} ({'JIT' if j else 'interp.'})" for c, _, _, j in found]
    head += ["CPython / hrust"] if any(c == "CPython" for c, *_ in found) else []
    print("| " + " | ".join(head) + " |")
    print("|---" + "|---:" * (len(head) - 1) + "|")
    for b, t_rs, t_h, cells in rows:
        line = [b, fmt(t_rs), f"**{t_h:.0f}**"] + [fmt(c) for c in cells]
        cp = [c for (col, *_), c in zip(found, cells) if col == "CPython"]
        if cp:
            v = cp[0]
            line.append("—" if v is None or isinstance(v, tuple) else f"{v / t_h:.1f}×")
        print("| " + " | ".join(line) + " |")


if __name__ == "__main__":
    main()
