//! Snapshots: for every test program and example, `run → snapshot at step N →
//! resume` must give exactly the output of an uninterrupted run, for several N
//! (including a chain of two snapshots). Also: identical state gives identical
//! bytes, damaged files are rejected, and the stop-file trigger works.

use std::path::{Path, PathBuf};

use hrust::vm::{Limits, SnapshotTrigger};
use hrust::{Outcome, ResumeOptions, EXIT_SNAPSHOT};

fn programs() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut v: Vec<PathBuf> = ["tests/programs", "examples"]
        .iter()
        .flat_map(|d| std::fs::read_dir(root.join(d)).unwrap().map(|e| e.unwrap().path()))
        .map(|p| if p.is_dir() { p.join("main.hrs") } else { p })
        .filter(|p| p.is_file() && p.extension().map(|e| e == "hrs").unwrap_or(false))
        .collect();
    v.sort();
    if let Ok(only) = std::env::var("HRUST_ONLY") {
        v.retain(|p| p.to_string_lossy().contains(&only));
    }
    v
}

fn perms_of(text: &str) -> hrust::perms::Permissions {
    let mut perms = hrust::perms::Permissions::default();
    // a `#!/usr/bin/env -S hrust run --allow-...` line grants its flags too
    if let Some(shebang) = text.lines().next().filter(|l| l.starts_with("#!")) {
        for f in shebang.split_whitespace().filter(|w| w.starts_with("--allow")) {
            perms.parse_flag(f).unwrap();
        }
    }
    for line in text.lines().skip_while(|l| l.starts_with("#!")).take_while(|l| l.starts_with("//")) {
        if let Some(flags) = line.strip_prefix("// hrust-args:") {
            for f in flags.split_whitespace() {
                perms.parse_flag(f).unwrap();
            }
        }
    }
    perms
}

fn at(n: u64) -> SnapshotTrigger {
    SnapshotTrigger { at: Some(n), ..Default::default() }
}

/// Output of a run that may have been split by snapshots.
struct Joined {
    stdout: Vec<u8>,
    stderr: String,
    code: i32,
    snapshots: usize,
}

fn add(j: &mut Joined, o: &Outcome) {
    j.stdout.extend_from_slice(&o.stdout);
    for line in o.stderr.split_inclusive('\n') {
        if !line.starts_with("hrust: no snapshot taken") {
            j.stderr.push_str(line);
        }
    }
    j.code = o.code;
}

/// Run with snapshots at the given step counts (each counted from the start
/// of its segment), resuming after each.
fn split_run(prog: &hrust::bytecode::Program, perms: &hrust::perms::Permissions, points: &[u64]) -> Result<Joined, String> {
    let limits = Limits { perms: perms.clone(), snapshot: at(points[0]), ..Default::default() };
    let first = hrust::run_program(prog, &limits, true);
    let mut j = Joined { stdout: vec![], stderr: String::new(), code: 0, snapshots: 0 };
    add(&mut j, &first);
    let mut snap = first.snapshot;
    let mut k = 1;
    while let Some(bytes) = snap {
        j.snapshots += 1;
        if j.code != EXIT_SNAPSHOT {
            return Err(format!("snapshot taken but exit code is {}", j.code));
        }
        let trigger = points.get(k).map(|n| at(*n)).unwrap_or_default();
        k += 1;
        let opts = ResumeOptions { perms: perms.clone(), snapshot: trigger, ..Default::default() };
        let o = hrust::resume_program(&bytes, &opts, true)?;
        add(&mut j, &o);
        snap = o.snapshot;
    }
    Ok(j)
}

fn check_program(src: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(src).map_err(|e| e.to_string())?;
    let file = src.to_string_lossy().to_string();
    let perms = perms_of(&text);
    let prog = hrust::compile_source_with(&text, &file, &perms).map_err(|d| d.render(&file))?;
    let full = hrust::run_program(&prog, &Limits { perms: perms.clone(), ..Default::default() }, true);
    let f = full.fuel_used;
    let mut plans: Vec<Vec<u64>> = vec![vec![1], vec![f / 3, f / 3], vec![f / 2], vec![f.saturating_sub(5).max(1)]];
    plans.dedup();
    let mut taken = 0;
    for plan in &plans {
        let j = split_run(&prog, &perms, plan)?;
        taken += j.snapshots;
        if j.stdout != full.stdout || j.code != full.code || j.stderr != full.stderr {
            return Err(format!(
                "snapshot at {:?} changed the result: code {} vs {}\n--- stdout (split)\n{}\n--- stdout (full)\n{}\n--- stderr (split)\n{}\n--- stderr (full)\n{}",
                plan,
                j.code,
                full.code,
                String::from_utf8_lossy(&j.stdout),
                String::from_utf8_lossy(&full.stdout),
                j.stderr,
                full.stderr
            ));
        }
    }
    Ok(taken)
}

#[test]
fn snapshot_resume_matches_full_run() {
    let progs = programs();
    let results: Vec<(PathBuf, Result<usize, String>)> = std::thread::scope(|s| {
        let chunks: Vec<&[PathBuf]> = progs.chunks(progs.len().div_ceil(4).max(1)).collect();
        let hs: Vec<_> = chunks
            .into_iter()
            .map(|c| {
                std::thread::Builder::new()
                    .stack_size(512 << 20)
                    .spawn_scoped(s, move || c.iter().map(|p| (p.clone(), check_program(p))).collect::<Vec<_>>())
                    .unwrap()
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    let mut failed = vec![];
    let mut taken = 0;
    for (p, r) in &results {
        match r {
            Ok(n) => taken += n,
            Err(e) => failed.push(format!("{}: {}", p.display(), e)),
        }
    }
    assert!(failed.is_empty(), "{} of {} programs failed:\n{}", failed.len(), results.len(), failed.join("\n\n"));
    assert!(taken > results.len(), "too few snapshots were taken ({})", taken);
}

const COUNTER: &str = r#"
use std::collections::HashMap;
use std::rc::Rc;
use std::cell::RefCell;

fn main() {
    let shared = Rc::new(RefCell::new(Vec::new()));
    let alias = Rc::clone(&shared);
    let mut m: HashMap<String, u64> = HashMap::new();
    let mut total = 0u64;
    for i in 0..20_000u64 {
        total = total.wrapping_mul(6364136223846793005).wrapping_add(i);
        if i % 4_000 == 0 {
            alias.borrow_mut().push(i);
            *m.entry(format!("k{}", i % 3)).or_insert(0) += 1;
        }
    }
    let mut keys: Vec<_> = m.keys().cloned().collect();
    keys.sort();
    println!("{} {:?} {:?} rc={}", total, shared.borrow(), keys, Rc::strong_count(&shared));
}
"#;

fn big<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(256 << 20).spawn(f).unwrap().join().unwrap()
}

#[test]
fn same_state_same_bytes() {
    big(|| {
        let prog = hrust::compile_source(COUNTER, "counter.hrs").unwrap();
        let limits = Limits { snapshot: at(50_000), ..Default::default() };
        let a = hrust::run_program(&prog, &limits, true).snapshot.unwrap();
        let b = hrust::run_program(&prog, &limits, true).snapshot.unwrap();
        assert_eq!(a, b);
        assert_eq!(&a[..8], hrust::snapshot::MAGIC);
        // resume, then snapshot again right away: the state is unchanged
        let opts = ResumeOptions { snapshot: at(0), ..Default::default() };
        let c = hrust::resume_program(&a, &opts, true).unwrap();
        assert_eq!(c.snapshot.as_deref(), Some(&a[..]));
    })
}

#[test]
fn damaged_snapshots_are_rejected() {
    big(|| {
        let prog = hrust::compile_source(COUNTER, "counter.hrs").unwrap();
        let limits = Limits { snapshot: at(50_000), ..Default::default() };
        let a = hrust::run_program(&prog, &limits, true).snapshot.unwrap();
        let opts = ResumeOptions::default();
        let mut flipped = a.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0x40;
        let e = hrust::resume_program(&flipped, &opts, true).err().unwrap();
        assert!(e.contains("corrupted"), "{}", e);
        let e = hrust::resume_program(&a[..a.len() - 3], &opts, true).err().unwrap();
        assert!(e.contains("corrupted"), "{}", e);
        let e = hrust::resume_program(b"not a snapshot at all, sorry", &opts, true).err().unwrap();
        assert!(e.contains("bad magic"), "{}", e);
        let out = hrust::resume_program(&a, &opts, true).unwrap();
        assert_eq!(out.code, 0);
    })
}

#[test]
fn stop_file_trigger() {
    big(|| {
        let src = "fn main() { let mut i = 0u64; loop { i += 1; if i == 3 { println!(\"started\"); } } }";
        let prog = hrust::compile_source(src, "forever.hrs").unwrap();
        let dir = std::env::temp_dir().join(format!("hrust-snap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stop = dir.join("STOP");
        std::fs::write(&stop, "").unwrap();
        let limits = Limits { snapshot: SnapshotTrigger { file: Some(stop.clone()), ..Default::default() }, ..Default::default() };
        let out = hrust::run_program(&prog, &limits, true);
        let _ = std::fs::remove_file(&stop);
        assert_eq!(out.code, EXIT_SNAPSHOT, "{}", out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "started\n");
        // the resumed program keeps looping until its fuel runs out
        let opts = ResumeOptions { fuel: Some(10_000), ..Default::default() };
        let r = hrust::resume_program(out.snapshot.as_ref().unwrap(), &opts, true).unwrap();
        assert_eq!(r.code, hrust::EXIT_FUEL);
        assert!(r.stdout.is_empty());
    })
}

#[test]
fn no_safe_point_is_reported() {
    big(|| {
        // the whole computation runs inside an iterator callback (a closure
        // in a variable, so the chain is not fused into one loop)
        let src = "fn main() { let f = |x: u64| { let mut a = 0u64; for k in 0..x { a += k; } a }; let s: u64 = (0..2000u64).map(f).sum(); println!(\"{}\", s); }";
        let prog = hrust::compile_source(src, "cb.hrs").unwrap();
        let limits = Limits { snapshot: at(1000), ..Default::default() };
        let out = hrust::run_program(&prog, &limits, true);
        assert_eq!(out.code, 0);
        assert!(out.snapshot.is_none());
        assert!(out.stderr.contains("no snapshot taken"), "{}", out.stderr);
    })
}

#[test]
fn fused_iterator_loop_is_a_safe_point() {
    big(|| {
        // a literal closure in a range chain is compiled inline, so the loop
        // can be snapshotted and resumed
        let src = "fn main() { let s: u64 = (0..2000u64).map(|x| { let mut a = 0u64; for k in 0..x { a += k; } a }).sum(); println!(\"{}\", s); }";
        let prog = hrust::compile_source(src, "fused.hrs").unwrap();
        let full = hrust::run_program(&prog, &Limits::default(), true);
        assert_eq!(full.code, 0);
        let limits = Limits { snapshot: at(1000), ..Default::default() };
        let out = hrust::run_program(&prog, &limits, true);
        assert_eq!(out.code, EXIT_SNAPSHOT, "{}", out.stderr);
        let r = hrust::resume_program(out.snapshot.as_ref().unwrap(), &ResumeOptions::default(), true).unwrap();
        assert_eq!(r.code, 0);
        assert_eq!(r.stdout, full.stdout);
    })
}

#[test]
fn iter_mut_loop_snapshot_resumes() {
    big(|| {
        // a lowered `iter_mut` loop holds the element in a register while
        // the vector has a hole: a snapshot must carry both
        let src = "#[derive(Debug)] struct P { x: f64, n: u64 } impl P { fn step(&mut self) { self.x += 0.5; self.n += 1; } } \
                   fn main() { let mut ps: Vec<P> = (0..50).map(|i| P { x: i as f64, n: 0 }).collect(); \
                   for _ in 0..200 { for p in ps.iter_mut() { p.step(); if p.x > 60.0 { p.x -= 60.0; } } } \
                   let s: f64 = ps.iter().map(|p| p.x).sum(); println!(\"{} {:?}\", s, ps[7]); }";
        let prog = hrust::compile_source(src, "itermut.hrs").unwrap();
        let full = hrust::run_program(&prog, &Limits::default(), true);
        assert_eq!(full.code, 0, "{}", full.stderr);
        for at_step in [1_000u64, 7_777, 33_333] {
            let limits = Limits { snapshot: at(at_step), ..Default::default() };
            let out = hrust::run_program(&prog, &limits, true);
            assert_eq!(out.code, EXIT_SNAPSHOT, "{}", out.stderr);
            let r = hrust::resume_program(out.snapshot.as_ref().unwrap(), &ResumeOptions::default(), true).unwrap();
            assert_eq!(r.code, 0);
            assert_eq!(r.stdout, full.stdout);
        }
    })
}
