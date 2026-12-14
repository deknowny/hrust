//! The sandbox holds against hostile programs: a program never crashes the
//! host, and `--allow-read` / `--allow-write` cannot be left through symlinks.

use hrust::engine::Engine;
use hrust::perms::Permissions;

/// Stack of the threads that compile and run here: the documented minimum
/// for an embedding host (docs/embedding.md).
const HOST_STACK: usize = 64 << 20;

fn on_host_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(HOST_STACK).spawn(f).unwrap().join().unwrap()
}

/// Compile `src` with an engine that denies everything; the error codes, or
/// an empty list when it compiles.
fn compile_errors(src: String) -> Vec<String> {
    // no compile budget: a debug build of the tests is slow
    on_host_stack(move || match Engine::new().compile_timeout(None).compile(&src, "deep.hrs") {
        Ok(_) => vec![],
        Err(d) => d.all().iter().map(|e| e.code.to_string()).collect(),
    })
}

fn wrap_main(body: &str) -> String {
    format!("fn main() {{\n    let _x = {};\n}}\n", body)
}

const DEEP: usize = 200_000;

#[test]
fn deep_parentheses_are_rejected() {
    let src = wrap_main(&format!("{}1{}", "(".repeat(DEEP), ")".repeat(DEEP)));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn deep_blocks_are_rejected() {
    let src = format!("fn main() {{ {}{} }}\n", "{".repeat(DEEP), "}".repeat(DEEP));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn long_operator_chain_is_rejected() {
    let src = wrap_main(&format!("0u64{}", " + 1".repeat(DEEP)));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn long_method_chain_is_rejected() {
    let src = wrap_main(&format!("String::new(){}", ".clone()".repeat(DEEP)));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn long_unary_chain_is_rejected() {
    let src = wrap_main(&format!("{}true", "!".repeat(DEEP)));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn long_cast_chain_is_rejected() {
    let src = wrap_main(&format!("1u8{}", " as u8".repeat(DEEP)));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn deep_types_are_rejected() {
    let src = format!("fn main() {{\n    let _v: {}u8{} = Vec::new();\n}}\n", "Vec<".repeat(DEEP), ">".repeat(DEEP));
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn long_else_if_chain_is_rejected() {
    let arms: String = (1..DEEP).map(|i| format!(" else if n == {} {{}}", i)).collect();
    let src = format!("fn main() {{\n    let n = 3;\n    if n == 0 {{}}{}\n}}\n", arms);
    assert_eq!(compile_errors(src), ["H010"]);
}

#[test]
fn deep_patterns_are_rejected() {
    let src = format!("fn main() {{\n    let {}x{} = 1;\n}}\n", "(".repeat(DEEP), ")".repeat(DEEP));
    assert_eq!(compile_errors(src), ["H010"]);
}

/// Real programs stay far below the limit: nesting a little under it compiles
/// on the host stack (the later passes recurse over the tree too).
#[test]
fn nesting_below_the_limit_compiles() {
    let n = 200;
    assert_eq!(compile_errors(wrap_main(&format!("{}1{}", "(".repeat(n), ")".repeat(n)))), Vec::<String>::new());
    assert_eq!(compile_errors(wrap_main(&format!("0u64{}", " + 1".repeat(n)))), Vec::<String>::new());
    assert_eq!(compile_errors(wrap_main(&format!("String::new(){}", ".clone()".repeat(n)))), Vec::<String>::new());
    let arms: String = (1..n).map(|i| format!(" else if n == {} {{}}", i)).collect();
    assert_eq!(compile_errors(format!("fn main() {{\n    let n = 3;\n    if n == 0 {{}}{}\n}}\n", arms)), Vec::<String>::new());
}

/// A long function body compiles in about linear time, and a compilation
/// past `Engine::compile_timeout` is stopped with H030.
#[test]
fn long_bodies_compile_fast_and_the_compile_budget_holds() {
    let body = |n: usize| {
        format!("fn main() {{\n    let mut x: u64 = 0;\n{}    println!(\"{{}}\", x);\n}}\n", "    x = x.wrapping_add(1);\n".repeat(n))
    };
    let src = body(20_000);
    let started = std::time::Instant::now();
    assert_eq!(compile_errors(src), Vec::<String>::new());
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "20 000 statements took {:?}", started.elapsed());
    let src = body(200_000);
    let codes = on_host_stack(move || {
        let mut engine = Engine::new();
        engine.compile_timeout(Some(std::time::Duration::from_millis(50)));
        match engine.compile(&src, "long.hrs") {
            Ok(_) => vec![],
            Err(d) => d.all().iter().map(|e| e.code.to_string()).collect::<Vec<_>>(),
        }
    });
    assert_eq!(codes, ["H030"]);
}

// --- --allow-read / --allow-write and symlinks ----------------------------------------------

#[cfg(unix)]
mod fs {
    use super::*;
    use std::path::PathBuf;

    /// A fresh directory with `root/` (the grant) and `outside/` (a sibling).
    /// Under the system temp directory, which is reached through a symlink on
    /// macOS (`/var` -> `/private/var`).
    fn sandbox(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("hrust-sandbox-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("root")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        (base.join("root"), base.join("outside"))
    }

    fn perms(root: &std::path::Path) -> Permissions {
        let mut p = Permissions::default();
        p.parse_flag(&format!("--allow-read={}", root.display())).unwrap();
        p.parse_flag(&format!("--allow-write={}", root.display())).unwrap();
        p
    }

    fn run(perms: Permissions, src: String) -> String {
        on_host_stack(move || {
            let mut engine = Engine::new();
            engine.permissions(perms);
            let out = engine.eval(&src, "fs.hrs", &[]).unwrap_or_else(|d| panic!("{}", d.render("fs.hrs")));
            assert_eq!(out.code, 0, "{}", out.stderr);
            String::from_utf8(out.stdout).unwrap()
        })
    }

    fn quoted(p: &std::path::Path) -> String {
        format!("{:?}", p.display().to_string())
    }

    #[test]
    fn directories_cannot_be_created_through_a_symlink() {
        let (root, outside) = sandbox("mkdir");
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let src =
            format!("fn main() {{\n    println!(\"{{}}\", std::fs::create_dir_all({}).is_ok());\n}}\n", quoted(&root.join("link/a/b")));
        assert_eq!(run(perms(&root), src), "false\n");
        assert!(!outside.join("a").exists(), "a directory was created outside the root");
    }

    #[test]
    fn a_dangling_symlink_cannot_create_its_target() {
        let (root, outside) = sandbox("dangling");
        std::os::unix::fs::symlink(outside.join("target.txt"), root.join("link")).unwrap();
        let src = format!("fn main() {{\n    println!(\"{{}}\", std::fs::write({}, \"x\").is_ok());\n}}\n", quoted(&root.join("link")));
        assert_eq!(run(perms(&root), src), "false\n");
        assert!(!outside.join("target.txt").exists(), "a file was created outside the root");
    }

    #[test]
    fn a_symlink_inside_the_root_is_followed() {
        let (root, _) = sandbox("inside");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("alias")).unwrap();
        let src = format!(
            "fn main() {{\n    std::fs::create_dir_all({}).unwrap();\n    std::fs::write({}, \"ok\").unwrap();\n    println!(\"{{}}\", std::fs::read_to_string({}).unwrap());\n}}\n",
            quoted(&root.join("alias/a/b")),
            quoted(&root.join("alias/a/b/f.txt")),
            quoted(&root.join("real/a/b/f.txt"))
        );
        assert_eq!(run(perms(&root), src), "ok\n");
    }

    /// The grant names the root through a symlinked prefix (`/tmp`, `/var` on
    /// macOS) while the program's paths resolve to the real one, and the other
    /// way round.
    #[test]
    fn a_root_given_through_a_symlink_matches_its_real_path() {
        let (root, outside) = sandbox("alias-root");
        let alias = outside.join("root-alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let real = root.canonicalize().unwrap();
        let src = format!(
            "fn main() {{\n    std::fs::write({}, \"a\").unwrap();\n    println!(\"{{}}\", std::fs::read_to_string({}).unwrap());\n}}\n",
            quoted(&real.join("f.txt")),
            quoted(&alias.join("f.txt"))
        );
        assert_eq!(run(perms(&alias), src.clone()), "a\n");
        assert_eq!(run(perms(&real), src), "a\n");
    }
}
