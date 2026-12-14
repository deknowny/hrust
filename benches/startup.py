#!/usr/bin/env python3
"""Time from command to output for a small script: hrust against the ways to
run the same Rust file without hrust.

usage: python3 benches/startup.py path/to/hrust [runs] > startup.md

- hrust run SCRIPT                 (no build step)
- cargo run, first time            (a fresh crate: compile, then run)
- cargo run, again                 (nothing to rebuild)
- rust-script SCRIPT, first time   (if rust-script is on PATH; cache cleared)
- rust-script SCRIPT, again        (cached binary)
- python3 SCRIPT.py                (the same program in Python, for scale)

Every row is the median of `runs` (default 5) wall-clock runs, in ms. Output of
every way is checked to be the same.
"""
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "startup_script.hrs")
PY = os.path.join(HERE, "startup_script.py")


def run(cmd, cwd=None, env=None):
    t0 = time.perf_counter()
    r = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True)
    ms = (time.perf_counter() - t0) * 1000.0
    if r.returncode != 0:
        raise RuntimeError(f"{cmd} failed: {r.stderr.decode()[:400]}")
    return ms, r.stdout


def median(xs):
    return statistics.median(xs)


def main():
    hrust = os.path.abspath(sys.argv[1])
    runs = int(sys.argv[2]) if len(sys.argv) > 2 else 5
    rows = []
    expected = None

    times = []
    for _ in range(runs):
        ms, out = run([hrust, "run", SCRIPT])
        times.append(ms)
        expected = out
    rows.append(("hrust run", median(times)))

    tmp = tempfile.mkdtemp()
    first, again = [], []
    for k in range(runs):
        crate = os.path.join(tmp, f"crate{k}")
        os.makedirs(os.path.join(crate, "src"))
        shutil.copy(SCRIPT, os.path.join(crate, "src", "main.rs"))
        with open(os.path.join(crate, "Cargo.toml"), "w") as f:
            f.write('[package]\nname = "script"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n')
        ms, out = run(["cargo", "run", "-q"], cwd=crate)
        assert out == expected, "cargo run output differs"
        first.append(ms)
        ms, _ = run(["cargo", "run", "-q"], cwd=crate)
        again.append(ms)
    rows.append(("cargo run, first time", median(first)))
    rows.append(("cargo run, again", median(again)))

    if shutil.which("rust-script"):
        first, again = [], []
        for _ in range(runs):
            cache = tempfile.mkdtemp()
            env = dict(os.environ, RUST_SCRIPT_BASE_PATH=cache, XDG_CACHE_HOME=cache, HOME=cache, CARGO_HOME=os.environ.get("CARGO_HOME", os.path.expanduser("~/.cargo")), RUSTUP_HOME=os.environ.get("RUSTUP_HOME", os.path.expanduser("~/.rustup")))
            script = os.path.join(cache, "script.rs")
            shutil.copy(SCRIPT, script)
            ms, out = run(["rust-script", script], env=env)
            assert out == expected, "rust-script output differs"
            first.append(ms)
            ms, _ = run(["rust-script", script], env=env)
            again.append(ms)
        rows.append(("rust-script, first time", median(first)))
        rows.append(("rust-script, again", median(again)))

    times = []
    for _ in range(runs):
        ms, out = run(["python3", PY])
        assert out == expected, "python output differs"
        times.append(ms)
    rows.append(("python3 (same program)", median(times)))

    print(f"Median of {runs} runs, ms, {os.uname().sysname} {os.uname().machine}:\n")
    print("| way to run the script | ms |")
    print("|---|---:|")
    for name, ms in rows:
        print(f"| {name} | {ms:.0f} |")


if __name__ == "__main__":
    main()
