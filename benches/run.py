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


def main():
    hrust = os.path.abspath(sys.argv[1])
    runs = int(sys.argv[2]) if len(sys.argv) > 2 else 5
    tmp = tempfile.mkdtemp()
    py = shutil.which("python3")
    lua = shutil.which("lua") or shutil.which("lua5.4") or shutil.which("luajit")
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
        t_py = t_lua = None
        if py and os.path.exists(os.path.join(HERE, b + ".py")):
            t_py, out_py = timed([py, os.path.join(HERE, b + ".py")], runs)
        if lua and os.path.exists(os.path.join(HERE, b + ".lua")):
            t_lua, _ = timed([lua, os.path.join(HERE, b + ".lua")], runs)
        rows.append((b, t_rs, t_h, t_py, t_lua))

    def f(x):
        return "—" if x is None else f"{x:.0f}"

    def ratio(a, b):
        return "—" if a is None or b is None else f"{a / b:.1f}×"

    print(f"Hardware: {cpu_name()}, {os.cpu_count()} cpus, {platform.system()} {platform.machine()}")
    pyv = subprocess.run([py, "--version"], capture_output=True, text=True).stdout.strip() if py else "none"
    luav = subprocess.run([lua, "-v"], capture_output=True, text=True).stdout.strip() or "lua" if lua else "none"
    rustv = subprocess.run(["rustc", "--version"], capture_output=True, text=True).stdout.strip()
    print(f"Runtimes: {rustv}; {pyv}; {luav}. Median of {runs} runs, wall time in ms (includes process start).")
    print()
    print("| bench | rustc -O | hrust | CPython | Lua | hrust / rustc | CPython / hrust |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    for b, t_rs, t_h, t_py, t_lua in rows:
        print(f"| {b} | {f(t_rs)} | {f(t_h)} | {f(t_py)} | {f(t_lua)} | {ratio(t_h, t_rs)} | {ratio(t_py, t_h)} |")


if __name__ == "__main__":
    main()
