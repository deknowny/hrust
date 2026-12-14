#!/usr/bin/env python3
"""Copy the sources the hrust-std crates are built from into their packages.

batteries/ (and src/perms.rs) are the one source: the VM embeds them, and the
crates under hrust-std/ (and hrust-cli's TLS client) compile copies of them, so
that each crate is self-contained for `cargo package` / crates.io. The copies
are byte-identical (line numbers in panics stay right), except `#[path]`
attributes pointing into the new place. Edit batteries/, then run this.

usage: python3 scripts/sync-std.py          # write the copies
       python3 scripts/sync-std.py --check  # fail if a copy is stale (CI)
"""
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# (source, copy, [(text, replacement)])
COPIES = [
    ("batteries/hrust_std.rs", "hrust-std/src/lib.rs", []),
    ("batteries/std_process.hrs", "hrust-std/src/std_process.hrs", []),
    ("batteries/std_net.hrs", "hrust-std/src/std_net.hrs", []),
    ("batteries/hrust_rt.rs", "hrust-std/rt/src/lib.rs", [('#[path = "../src/perms.rs"]', '#[path = "perms.rs"]')]),
    ("src/perms.rs", "hrust-std/rt/src/perms.rs", []),
    ("batteries/hrust_posix.rs", "hrust-std/rt/src/hrust_posix.rs", []),
    ("batteries/hrust_process_ops.rs", "hrust-std/rt/src/hrust_process_ops.rs", []),
    ("batteries/hrust_fs_ops.rs", "hrust-std/rt/src/hrust_fs_ops.rs", []),
    ("batteries/hrust_tls.rs", "hrust-std/rt/src/hrust_tls.rs", []),
    ("batteries/serde_json.hrs", "hrust-std/serde_json/src/lib.rs", []),
    ("batteries/regex.hrs", "hrust-std/regex/src/lib.rs", []),
    ("batteries/humantime.hrs", "hrust-std/humantime/src/lib.rs", []),
    ("batteries/ureq.hrs", "hrust-std/ureq/src/lib.rs", []),
    ("batteries/hrust_os.hrs", "hrust-std/hrust_os/src/lib.rs", []),
    ("batteries/hrust_tls.rs", "hrust-cli/src/hrust_tls.rs", []),
]


def main():
    check = "--check" in sys.argv[1:]
    stale = []
    for src, dst, edits in COPIES:
        with open(os.path.join(ROOT, src), encoding="utf-8") as f:
            text = f.read()
        for old, new in edits:
            if old not in text:
                sys.exit(f"{src}: expected `{old}`")
            text = text.replace(old, new)
        path = os.path.join(ROOT, dst)
        current = None
        if os.path.exists(path):
            with open(path, encoding="utf-8") as f:
                current = f.read()
        if current == text:
            continue
        if check:
            stale.append(dst)
            continue
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        print(f"wrote {dst}")
    if stale:
        sys.exit("stale copies (run python3 scripts/sync-std.py): " + ", ".join(stale))


if __name__ == "__main__":
    main()
