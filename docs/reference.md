# hrust language reference

hrust ("хруст", files `.hrs`) is a subset of Rust executed by a sandboxed
register-bytecode VM. One binary, `hrust`, with the commands `run`, `check`,
`resume`, `repl`. No rustc, no cargo, no external crates.

**Contents**

1. [The contract](#1-the-contract)
2. [Syntax subset](#2-syntax-subset)
3. [Types and semantics](#3-types-and-semantics)
4. [VM model: registers, fuel, memory, determinism](#4-vm-model)
5. [Panics](#5-panics)
6. [Modes and permissions](#6-modes-and-permissions)
7. [CLI](#7-cli)
8. [Check errors](#8-check-errors)
9. [Tests](#9-tests)

## 1. The contract

hrust aims to match the output and exit status of Rust 2021 debug builds for
its supported subset. The differential corpus compares `hrust run` with
rustc, including panic messages and source locations. Deliberate differences
include insertion order for `HashMap` and `HashSet`, deterministic thread
scheduling, virtual clock formatting and execution limits. [Known differences](borrowck-gaps.md)

- hrust is a *subset*: programs outside the subset are rejected by `check`
  with an error pointing at the construct (`H0xx`, see §7).
- `check` includes a borrow checker (§3.2): programs rustc rejects for
  borrow reasons are rejected too, on the test corpus with rustc's line. The
  known differences are listed in [docs/borrowck-gaps.md](borrowck-gaps.md);
  stricter than rustc is allowed there, more lenient is a bug.
- `check` is a type checker for the subset, not a full rustc. Where it is more
  lenient than rustc, the program is outside the contract; such leniency is a
  bug to be closed, never a feature to rely on.
- Reference levels: inferred types keep `&T` / `&mut T` (pattern default
  binding modes and `for` over `&v` / `&mut v` included). A value where a
  reference is declared, or a reference where a value is declared, is rejected
  (H003) for arguments of the program's own functions and methods and for
  annotated `let`s. Still lenient: operators on references (`&a + b`) and
  arguments of built-in methods.

## 2. Syntax subset

Items
- `fn`, generic `fn<T: Bound + .., U>` with `where` clauses, turbofish
  `f::<T>()`, `impl Trait` in argument position (an anonymous type parameter),
  `impl Iterator<Item = T>` and `impl Fn(..)` in return position. Closure
  parameters: `impl Fn(A) -> B`, `impl FnMut(..)`, `F: Fn(..)` bounds,
  `&dyn Fn(..)`, `Box<dyn Fn(..)>`.
- `struct` (named, tuple, unit), `enum` (unit, tuple and struct variants,
  explicit discriminants on unit-only enums for `as` casts), both optionally
  generic: `struct Stack<T> { .. }`, `enum Tree<T> { .. }`, bounds and `where`.
- `impl Type { .. }`, `impl<T: Bound> Type<T> { .. }`, `impl Type<i32> { .. }` —
  methods (`self`, `&self`, `&mut self`, `mut self`), associated functions,
  generic methods; `Self`.
- User traits (§3.1): `trait Name: Super { fn required(&self); fn provided(&self) { .. } type Item; }`,
  `impl Trait for Type` (user types and built-in types like `i64`, `String`),
  `impl<T: Bound> Trait for Wrapper<T>`, blanket `impl<T: Display> Trait for T`,
  default methods, supertraits, static trait methods (`T::new()`), calls as
  `x.m()`, `Type::m(..)`, `Trait::m(&x)`, `T::m()`; trait objects `Box<dyn Trait>`,
  `&dyn Trait`, `&mut dyn Trait`.
- Trait bounds: user traits and `Display`, `Debug`, `Clone`, `Copy`, `PartialEq`,
  `Eq`, `PartialOrd`, `Ord`, `Hash`, `Default`, `ToString`,
  `Iterator<Item = T>`, `Fn*`; `Sized`, `Send`, `Sync`, `?Sized` and lifetime
  bounds are accepted and need no check.
- Std trait impls: `fmt::Display`, `fmt::Debug` (non-generic types; used by
  `{:?}` and by derived `Debug` of types holding them; `{:#?}` gets the same
  text), `Default`, `From<T>` (used by `?`, `T::from`,
  `.into()`; non-generic target types), `Iterator` (`type Item`, `fn next`; the
  type then works with `for`, every adapter and consumer, and as
  `impl Iterator`). `Clone`, `Copy`, `PartialEq`, `Eq`, `PartialOrd`,
  `Ord`, `Hash` come from `#[derive]` only.
- Operator traits (`std::ops`): `Add`, `Sub`, `Mul`, `Div`, `Rem`, `BitAnd`,
  `BitOr`, `BitXor`, `Shl`, `Shr` (with any right-hand type: `impl Mul<f64> for V`,
  `impl Mul<V> for f64`), `Neg`, `Not`, `AddAssign` & co., `Index` / `IndexMut`
  (`grid[(x, y)] = v`); `type Output`; bounds `T: Add<Output = T>` (built-in
  arithmetic or the impl, per instance).
- Generic traits `trait Repo<T>`: several impls of one trait with different
  arguments for one type (chosen by the expected result type), bounds
  `R: Repo<User>` (inferring the type's parameters from the impl), default
  methods using the trait's parameters.
- Qualified paths `<T as Trait>::f` and `<T>::f` (resolved on `T`).
- `IntoIterator<Item = T>` bounds (`fn args<I: IntoIterator<Item = S>>(xs: I)`):
  arrays, `Vec`, slices, references to them, maps, sets, ranges, `Option`,
  iterators and user iterators; `for` over the parameter and `.into_iter()`.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]`;
  other attributes (`#[allow(..)]`, `#![allow(..)]`) are accepted and ignored.
- `const NAME: T = expr;` (global and in impls); `&CONST` is promoted to a
  `'static` borrow, as in rustc.
- Type aliases `type Name<T> = Path<..>;` (to a path type: `Result<T, E>`,
  `BTreeMap<K, V>`, `Vec<Vec<u8>>`, user types), in any module and through
  `use`; expanded where used, also in expressions (`Map::new()`). Aliases of
  tuple, reference or function types are rejected (H010).
- Modules: `mod name { .. }` and `mod name;` (loads `name.hrs` or `name/mod.hrs`
  next to the declaring file; a module file's own submodules live in the
  directory `name/`, as in Rust 2018), paths `crate::`, `self::`, `super::`,
  `a::b::Item`; `use` of items, modules, groups `{..}`, `self`, renames `as` and
  globs `*`; `pub use` re-exports; `pub`, `pub(crate)`, `pub(super)`,
  `pub(in path)` (all treated as visible in the crate). Privacy follows Rust:
  an item is visible in its module and the module's descendants unless it is
  `pub` (H015 otherwise). Panics and errors in module files report that file.
- `use std::collections::{HashMap, HashSet, BTreeMap, BTreeSet, VecDeque}`, `use std::fmt`,
  `use std::fmt::Display`, `use std::cmp::Ordering`, `use std::cmp::{min, max}`,
  `use Enum::{A, B}` / `use Enum::*` for own enums. Paths that are not
  in the prelude must be imported, as in Rust.

Statements and expressions
- `let` with patterns, type annotations and `let .. else`; blocks; `if`,
  `if let`, `match` with guards; `loop` (with `break value`), `while`,
  `while let`, `for` (ranges, `Vec`/arrays/slices by value/`&`/`&mut`,
  iterators, `HashMap`/`HashSet`); labels `'a:` with `break 'a`/`continue 'a`.
- Operators: arithmetic, bit, comparison, `&&`, `||`, `!`, unary `-`, `as`
  casts between numeric types/`char`/`bool`/`u8`, compound assignment,
  `&`, `&mut`, `*`, `?`, ranges `a..b`, `a..=b`, `a..`, `..b`, `..`.
- Closures `|a, b: T| expr`, `move |..| { .. }`; capture by reference or by move.
- Macros: `println!`, `print!`, `eprintln!`, `eprint!`, `format!`, `write!`,
  `writeln!`, `vec!`, `panic!`, `assert!`, `assert_eq!`, `assert_ne!`,
  `unreachable!`, `todo!`, `unimplemented!`, `matches!`. Format strings support
  positional/named/inline-captured arguments, `{:?}`, `{:#?}`, fill/align,
  sign, `#`, `0`, width, precision (incl. `$` and `*` forms), `x X o b e`.
- `macro_rules!` (§2.1).

Byte literals `b'a'` and byte strings `b"GET /\r\n"` (`&[u8; N]`).

Patterns: `_`, bindings (`mut`, `ref`, `ref mut`, `x @ p`), literals (incl.
negative numbers, chars, strings), ranges `a..=b`, tuples, structs (`..`),
tuple structs/variants, paths, or-patterns, `&p`, slice patterns
(`[a, b]`, `[first, .., last]`, `[x, rest @ ..]`).

Types: `i8 i16 i32 i64 isize u8 u16 u32 u64 usize f32 f64 bool char str String ()`,
tuples, `[T; N]`, `[T]`, `&T`, `&mut T`, `Vec<T>`, `Option<T>`, `Result<T, E>`,
`HashMap<K, V>`, `HashSet<T>`, `BTreeMap<K, V>`, `BTreeSet<T>`, `VecDeque<T>`,
`Box<T>`, `std::cmp::Ordering`, `ParseIntError`, `ParseFloatError`, user
structs/enums, closure types above, battery types (§6.1). `i128`/`u128` are rejected (H010).

Not supported (rejected by `check`): const generics, default type parameters,
associated consts in traits, manual `impl Clone/PartialEq/PartialOrd/Ord`,
formatting a `dyn Trait` value, `unsafe`,
`static`, async, procedural macros, randomness; I/O only through the
permissions of §6 (`fs`, `env`, `time`, `std::process`).

### 2.1 `macro_rules!`

Declarative macros as in Rust, expanded by the parser where they are invoked
(item, statement or expression position; `src/macros.rs`):

- Several rules, tried in order; matchers with literal tokens, groups and the
  fragments `expr ident ty tt literal block pat pat_param stmt path lifetime
  vis item`; repetitions `$(...)*`, `$(...)+`, `$(...)?` with an optional
  separator (`$(...),*`, `$(...);*`); nested repetitions; recursion (rustc's
  limit of 128 nested expansions); `$crate`. An `expr` fragment stays one
  expression (`$e * 2` with `1 + 1` is 4).
- Textual scope: a macro is visible after its definition, in nested blocks and
  modules (also module files declared after it); a definition inside a block or
  module ends with it unless the module has `#[macro_use]`. `#[macro_export]`
  is accepted and ignored (one crate).
- Hygiene: locals a macro body binds (`let`, `for`, closure parameters, `match`
  arms) are renamed per expansion, so they do not capture or shadow the
  caller's names; names passed in as fragments are the caller's.
- Expansion errors as rustc's (H001: `no rules expected`, `unexpected end of
  macro invocation`, `recursion limit reached`, invalid fragment specifiers,
  repetition count mismatches; H002 `cannot find macro`), at rustc's positions.
- Positions: a panic in expanded code is reported where rustc reports it — at
  the outermost invocation, unless the expression comes entirely from one
  fragment. Type and borrow errors in code written in a macro body are
  reported in the body, once per invocation, and errors in a fragment at the
  argument, as rustc does.

## 3. Types and semantics

- Static typing with local inference (unification). Integer literals default to
  `i32`, float literals to `f64`, as in Rust.
- Integer overflow, division by zero, shift overflow **panic** (rustc debug
  semantics, which the contract follows; `tests/programs/panic_overflow_*`).
- `as` casts follow Rust (truncation, saturating float→int, `u8 as char`).
- **Move = copy.** Every value has value semantics. Aggregates (strings,
  vectors, maps, structs, enums, tuples) are reference-counted and copied on
  write, so a move or a copy costs O(1) and mutation never leaks between
  copies. Since rustc forbids use after move, copying is indistinguishable from
  moving for valid programs.
- **`&T` = the value.** A shared reference is the value itself (nothing can
  mutate it while the reference lives in a valid program).
- **`&mut T` = reference to a slot.** A mutable reference is a *place*: an
  absolute register slot plus a path (`field`, `index`, `map key`,
  `enum payload`). Reading or writing through it walks the path. A place that no
  longer exists (only possible in programs rustc would reject) panics
  with `dangling reference`, never corrupts memory.
- `Rc<T>`, `Weak<T>`, `RefCell<T>`, `Cell<T>` (`std::rc`, `std::cell`) are
  shared heap cells. `Rc` keeps Rust's strong/weak counts: the compiler inserts
  drops at scope exit (and for overwritten places, consumed temporaries and
  `drop(x)`), so `Rc::strong_count` and `Weak::upgrade` behave as in Rust.
  `RefCell` borrow conflicts are reported as Rust's panics only while a
  `borrow_mut()` place is being accessed; guards are not tracked across
  statements (correct programs never hit the difference).
- Threads (`std::thread`, `std::sync`, `std::sync::mpsc`, atomics) run as
  fibers on one deterministic scheduler: a thread runs until it blocks
  (`join`, `recv` on an empty channel, `sleep`, `yield_now`), then the others
  get a turn in spawn order. `thread::sleep` advances a virtual clock, so
  sleeping is instant and ordered. When every thread is blocked the program
  stops with `error: deadlock` (exit 101). Output of a program whose
  interleaving Rust leaves unspecified is one of Rust's possible outputs.
- Other drops are not observable (no `Drop` impls); memory is
  reclaimed by reference counting.
- `HashMap`/`HashSet` iterate in **insertion order** (removal keeps the order
  of the rest). Rust leaves this order unspecified; programs must not depend on
  it to stay inside the contract. Differential tests never print unsorted
  `HashMap`/`HashSet` iteration: they sort, or use `BTreeMap`/`BTreeSet`
  (sorted, exactly as Rust).
- `sort_unstable*` are implemented as stable sorts (a valid choice; tests do not
  depend on the order of equal elements).
- `{:?}` of `f32`/`f64`, `Display` of numbers and `char`/`str` escaping
  follow Rust's std (implemented by the host's std formatting).

### 3.1 Traits and generics

- **Generics are monomorphized.** The checker type-checks a generic body once,
  with its type parameters as opaque types (`T` has only the methods of its
  bounds, as in Rust). The compiler emits one bytecode function per concrete
  instance (`largest::<i32>`, `largest::<char>`) and one runtime type per
  generic type instance (`Stack<i32>`), so typed opcodes, `Copy` moves and
  formatting are resolved statically, the VM knows nothing about generics, and
  the result maps 1:1 onto what rustc generates. Dictionary passing was rejected:
  it would need runtime type descriptors for every operator and formatter and
  would diverge from Rust's static dispatch.
- **Trait method calls** on concrete types resolve to the impl (or the trait's
  default method instantiated with `Self` = the type); on a type parameter they
  are resolved per instance.
- **`dyn Trait`** is the only dynamic dispatch, as in Rust: coercing a value
  (`Box::new(x)`, `&x`, `&mut x`) to `dyn Trait` pairs it with a type tag, and a
  call goes through a per-method dispatcher that switches on the tag. Only
  methods with `&self`/`&mut self` and no type parameters can be called on
  `dyn Trait` (object safety).
- **User iterators.** A value of a type implementing `Iterator` used where the
  built-in iterator machinery is needed (`for`, adapters, `impl Iterator`
  returns, `I: Iterator` parameters) is wrapped into a built-in iterator that
  calls the type's `next`.
- **Coherence** (rustc's E0119, reported as H011 for every conflicting impl):
  two impls of one trait overlap when their headers (self type and trait
  arguments, an omitted `Rhs` being `Self`) unify and the bounds of both may
  hold for the unified types. A bound is ruled out only as rustc does it: a
  program trait with no matching impl, or a std trait on a program type that
  lacks it; a std type may gain a std impl upstream (`impl<T: Display> Tr for T`
  conflicts with `impl Tr for Vec<i32>`). With overlap rejected, the matching
  impl is unique.
- **Orphan rule** (rustc's E0117 / E0210, reported as H016 with rustc's
  messages and positions): an impl of a std trait needs a program type among
  the self type and the trait's arguments, and no type parameter before the
  first one; `&T`, `&mut T` and `Box<T>` are looked through (fundamental).
  E0117 is at the `impl`, E0210 at the uncovered parameter. Inherent impls on
  std types are H016 too (E0116; E0390 for primitives, tuples, arrays and
  references). Errors come trait by trait as in rustc; an orphan impl that
  overlaps a generic std impl (`impl<T> From<T> for T`) is reported first in
  its trait and gets no overlap error.

### 3.2 Borrow checker

`check` lowers every function body (and every closure body) to MIR-lite
(`src/mir.rs`): basic blocks of statements over places (a local plus field,
deref and index projections), operands that copy or move, and rvalues that say
which operands' borrows may flow into the result. The borrow checker
(`src/borrowck.rs`) runs on it, in the spirit of NLL:

- **Moves.** Maybe-moved and uninitialized place paths flow forward: use after
  move, including partial (`p.name`), conditional and loop moves and moves
  into closures (H020, E0382); use of a binding that may be uninitialized
  (H020, E0381); moving out of a reference, `self.field` or an index (H026,
  E0507). Fields move separately; elements of `Vec` and values behind
  references do not.
- **Loans.** Every `&place` / `&mut place` (explicit, autoref of a method
  receiver, `ref` bindings and default binding modes) is a loan. The analysis
  tracks which loans each local's value may hold: copies, aggregates, closures
  (by their captures), call results by their signatures (a method returning a
  reference borrows its receiver; elision rules), and `&mut` arguments that
  store references (`v.push(&x)`). A loan is live where a live local holds
  it, so borrows end at their last use.
- **Conflicts** with live loans on overlapping places: a second `&mut`, `&mut`
  while shared-borrowed, reads while mutably borrowed (H021, E0499 / E0502 /
  E0503); assignment or move while borrowed (H022, E0506 / E0505).
  Method receivers taken by `&mut` are borrowed after the arguments are
  evaluated (two-phase borrows: `v.push(v.len())`); a `&mut` receiver that is
  already a reference is reborrowed. Arguments of `format!`-family macros and
  `assert_eq!` / `assert_ne!` are borrowed (`&arg`) where they are evaluated,
  as `format_args!` does: a later argument that moves, assigns or mutably
  borrows the same place conflicts (`println!("{} {}", s, take(s))` is H022).
- **Outlives.** A loan on a local still live when the local's storage ends
  (H023, E0597; E0716 for temporaries, which end with their statement unless a
  `let x = &temp` extends them to the block); returning a loan on a local
  (H023, E0515). Constants borrowed as `&[1, 2]` are promoted (`'static`).
- **Lifetimes in signatures.** Named lifetimes (`'a`, `'static`, struct
  lifetimes `Parser<'a>`, `impl<'a> Parser<'a>`) and Rust's elision rules
  decide what a call's result borrows: from an argument whose reference has a
  lifetime of the result, from the data behind it when only the pointee
  mentions it (`fn next(&mut self) -> Option<&'a str>` on `Parser<'a>` borrows
  the parsed text, not the parser), from nothing for `'static`. A borrowed
  result with an elided lifetime that elision cannot assign is H025 (E0106);
  returning a value borrowed from a parameter the result's lifetime does not
  cover is H023 (E0621, "lifetime may not live long enough"). Lifetime bounds
  (`T: 'a`, `'a: 'b`) are accepted and not checked.

Positions follow rustc's primary span line: the use for moves, the second
borrow for conflicts, the assignment or move for H022, the borrow for
E0597/E0716 and the returned expression for E0515.

## 4. VM model

- **Registers.** Each function has a fixed number of registers; frames are
  windows into one value stack (`Vec<Value>`). A value is a tagged slot:
  unboxed scalars (`bool`, integers as `i64` bit patterns, `f64`, `char`) or
  a reference-counted aggregate.
- **Typed opcodes.** Arithmetic and comparison opcodes carry the operand type
  (`AddI(i32)`, `AddF`, `LtU(u64)`, ...); the checker resolves every type, so
  the VM never decides semantics from runtime tags. A tag mismatch is an
  internal error (`H900`), not undefined behaviour.
- **Fuel.** Every basic block starts with `Fuel(n)`, n = instructions in the
  block; natives charge per element processed (sort, string building,
  collection, ...). Exhaustion stops the program:
  `error: fuel exhausted (N steps) at FILE.hrs:LINE:COL`, exit code 102.
  No limit in the CLI unless `--max-steps N`; an embedding `Engine`
  defaults to 10^9.
- **Memory limit.** Allocations are accounted in bytes (16 bytes per slot plus
  payload) and released when the last reference drops. Exceeding the limit
  stops the program: `error: memory limit exceeded (N bytes) at FILE.hrs:LINE:COL`,
  exit code 103. No limit in the CLI unless `--max-memory SIZE` (suffixes
  `K`, `M`, `G`); an embedding `Engine` defaults to 256 MiB.
  Call depth (20 000 frames) and the value stack are limited too:
  `error: stack overflow (call depth limit 20000) at FILE.hrs:LINE:COL`, exit 101.
- **Wall time** (embedding only, `Engine::timeout` / `Limits::timeout`):
  checked at fuel checkpoints and while the async runner waits for a host
  call or timer. The exit code is 105. Synchronous blocking calls must return
  before a run can stop.
- **Host functions** (embedding, `docs/embedding.md`): `module::name(..)` is
  a call of a function the host registered, checked against its declared
  signature; the result is `Result<T, String>`.
- **Determinism.** No clocks, randomness, environment, files or network. Same
  program + same limits ⇒ same output, same fuel consumption.
- **Safe interpreter.** VM errors are Rust `Result`s. The only `unsafe` in
  the core is in the Unix process bindings.

### 4.1 Snapshots

A running program can be stopped and its whole state written to a `.hsnap`
file; `hrust resume` continues it. Run, snapshot and resume print exactly what
an uninterrupted run prints, with the same fuel consumption.

- **Triggers.** `--snapshot-at N` (after N fuel steps), `--snapshot-on-signal`
  (SIGINT/SIGTERM via the CLI's `signals` feature; a second Ctrl-C kills),
  `--snapshot-on-file PATH` (PATH appears; checked every ~65 000 checkpoints).
  An embedding host sets `Limits::snapshot` (step count, an `AtomicBool`, or a file).
- **Safe points.** The VM stops at the first checkpoint (`Fuel` at a loop
  header or function entry) after the request where the main thread runs at
  its top level: not inside a callback of a host function (an iterator
  adapter, `sort_by`, ...) and with no thread waiting inside a host call.
  The checkpoint is undone and runs again on resume. If the program ends
  before reaching a safe point, no snapshot is written and hrust says so.
  The run stops with exit code 104.
- **Contents.** The program sources (all module files), remaining fuel, the
  memory limit, the virtual clock, every thread (state, frames, registers)
  and the heap reachable from them. Shared objects (`Rc`, `&mut` targets,
  cycles) are written once and keep their identity. Permissions, program
  arguments and output already printed are not stored: `resume` takes
  `--allow-*` flags again and may override `--max-steps` / `--max-memory`.
- **Format.** `HRSNAP\0\0`, format number, bytecode format number, the exact
  hrust version, a hash of the program; then sections `PROG`, `LIMS`, `STAT`
  (`tag[4]`, `len: u64`, payload; unknown sections are skipped); then a
  checksum of everything before it. Objects get ids in traversal order, so
  the same state always gives the same bytes. A snapshot is tied to the
  exact hrust version; other versions refuse it with a clear message.
  Damaged files are rejected by the checksum. A snapshot is data produced by
  hrust, not a sandbox boundary: a hand-crafted file can make `resume` crash
  (a Rust panic), but cannot execute host code or bypass the permissions
  granted to `resume`.

## 5. Panics

Format (stderr), exit code 101, same as rustc's binaries:

```
thread 'main' panicked at FILE.hrs:LINE:COL:
MESSAGE
```

Locations follow rustc: method calls (`unwrap`, `expect`, ...) point at the
method name; indexing at `[`; arithmetic at the start of the binary
expression; `panic!`-family macros at the macro name.

Messages follow std: `called \`Option::unwrap()\` on a \`None\` value`,
`called \`Result::unwrap()\` on an \`Err\` value: <Debug>`,
`index out of bounds: the len is L but the index is I`,
`attempt to add with overflow` (and subtract/multiply/negate/shift),
`attempt to divide by zero`, `attempt to calculate the remainder with a divisor of zero`,
`explicit panic`, `assertion failed: <expr>`,
`assertion \`left == right\` failed` + `  left: ..` / ` right: ..`, ...

## 6. Modes and permissions

- `hrust run` executes in the sandboxed VM (fuel, memory limit, determinism).
  It is the mode for untrusted code.
- hrust has no compiler mode (`hrust build` was removed). Native speed is an
  ordinary Cargo crate compiled by rustc: the program's files unchanged
  (`src/main.rs`, modules beside it as `.rs` files), its dependency named `std`
  the package `hrust-std` (`std = { package = "hrust-std", ... }`), and each
  battery it uses the package `hrust-std-NAME` under the battery's name
  (`serde_json = { package = "hrust-std-serde-json", ... }`). Use path
  dependencies into a checkout of `hrust-std/`. The package sources are
  synchronized from `batteries/`: `hrust-std` uses `batteries/hrust_std.rs`, std
  re-exported, with `fs` (paths checked), `env::args` (the script path first)
  and `env::vars` (sorted), `time::{Instant, SystemTime}` and `thread::sleep`
  (the virtual clock without `--allow-time`), `process` and `net` (the
  `std_process` / `std_net` batteries); `hrust-std-rt` (crate `hrust_rt`) is
  the leaf primitives on std, `batteries/hrust_rt.rs`, with the VM's
  permission code `src/perms.rs`; `hrust-std-serde-json`, `-regex`,
  `-humantime`, `-ureq` are `batteries/NAME.hrs` compiled as crates. The
  permissions are compiled in: `HRUST_GRANT` (the `--allow-*` flags, one per
  line; unset = everything denied) and `HRUST_SCRIPT` (`env::args()[0]`) in
  the crate's `.cargo/config.toml` `[env]`. `hrust check` with the same flags
  stays the gate (H013 and the subset) before cargo; overflow checks belong in
  the release profile (`overflow-checks = true`), as in `run`. The binary has
  no fuel and no memory limit (no limit code; `ulimit -v` is the launcher's
  business). `hrust-cli/tests/cargo_std.rs` checks that `hrust run` and the
  binary built this way give the same stdout, exit code and stderr (without
  Rust's thread ids and backtrace note; file names remapped to the `.hrs`
  names with `--remap-path-prefix`) on every program of `tests/programs`,
  `examples`, `tests/batteries` and `tests/modes`. Outside that contract: fuel
  and memory limits (exit 102 / 103 vs. none or the OS killing the process),
  `HashMap` order, the interleaving of threads (OS threads in the binary,
  fibers in `run`), `Debug` of `Instant` / `SystemTime`.
- Permissions (`--allow-read[=PATH]`, `--allow-write[=PATH]`,
  `--allow-net[=HOST]`, `--allow-run[=PROG]`, `--allow-env[=NAME]`,
  `--allow-time`) are off by default and the
  same for `run` and a cargo build with hrust-std (`HRUST_GRANT`). `check`
  rejects programs that use a capability they were not granted (error H013, by
  mention: `use std::fs` alone needs `--allow-read` or `--allow-write`; a
  read such as `fs::read_to_string` or `File::open` needs `--allow-read`, a
  write `--allow-write`),
  before running. Paths and
  hosts are checked at run time on every call: by the VM in `run`, by the
  hrust-std wrappers in a cargo build. A path outside
  the allowed roots is an ordinary `io::Error` of kind `PermissionDenied`
  (`hrust: path "x" is outside --allow-read="y"`), seen by the program like any
  other I/O error. The check follows symlinks: a path is inside a root when
  the file the OS would reach is (symlinks of every existing prefix resolved,
  the root resolved the same way, so `/tmp` and `/private/tmp` on macOS are
  one root); a dangling symlink is denied, since writing through it would
  create its target. The check and the operation are separate system calls:
  another process that swaps a symlink in between is not stopped. Without `--allow-time`, `Instant` and `SystemTime` run on
  the virtual clock (`SystemTime` starts at `--epoch`, default 0).
  `env::var` of a variable outside `--allow-env=NAME,...` is `NotPresent`, and
  `env::vars` lists only the granted ones. An empty value (`--allow-read=`)
  is an error, never "everything". In a cargo build this guards against
  mistakes, not against a malicious author; isolation is what `run` is for.
- Files and paths, with std's names and signatures. `std::path`: `Path`
  (`new`, `join`, `file_name`, `extension`, `file_stem`, `parent`,
  `display`, `to_str`, `to_string_lossy`, `to_path_buf`, `as_os_str`,
  `starts_with`, `ends_with`, `strip_prefix`, `with_extension`,
  `with_file_name`, `is_absolute`, `is_relative`, `has_root`; `exists`,
  `is_file`, `is_dir`, `is_symlink`, `metadata`, `read_dir`, which need
  `--allow-read` and see nothing outside it), `PathBuf` (`new`, `from`,
  `.into()`, `push`, `pop`, `set_extension`, `set_file_name`, `as_path`,
  `into_os_string`, and `Path`'s methods), `StripPrefixError`; `std::ffi`:
  `OsStr` (`new`, `to_str`, `to_string_lossy`, `to_os_string`, `len`,
  `is_empty`, `== "str"`), `OsString` (`new`, `from`, `push`, `into_string`,
  `as_os_str`); `to_string_lossy` is a `Cow<str>` (`into_owned`, `str`'s
  methods). `{:?}` prints them as std does; `{}` on a `Path` is rejected as in
  rustc (`.display()`). Paths order by components (`a/b` < `a-b`).
  `std::fs::File` (`open`: `--allow-read`, `create`: `--allow-write`,
  `metadata`, `sync_all`), `io::Read` (`read`, `read_to_string`,
  `read_to_end`), `io::Write` (`write`, `write_all`, `flush`, `write!` /
  `writeln!`), `io::BufReader<File>` (`new`, `io::BufRead`'s `read_line` and
  `lines`, `Read`); the traits must be in scope (`use std::io::{Read,
  Write}`, `use std::io::prelude::*`), as in rustc. `fs::read_dir` (an
  iterator of `io::Result<DirEntry>`: `path`, `file_name`, `metadata`,
  `file_type`; the order is the OS's, sort it), `fs::metadata`,
  `fs::symlink_metadata`, `Metadata` / `FileType` (`is_dir`, `is_file`,
  `is_symlink`, `len`, `file_type`). Every `std::fs` function takes any
  `AsRef<Path>` (`&str`, `String`, `&Path`, `PathBuf`, ...). Not supported:
  `OpenOptions`, `BufWriter`, `Path::components` / `iter`, `canonicalize`,
  `{:?}` of `File` / `Metadata` / `FileType` (platform-specific). Differences:
  [borrowck-gaps.md](borrowck-gaps.md#outside-the-borrow-checker-known-differences).

### Async embedding

The host registers async functions with `Engine::async_fn` and awaits
`Engine::run_async`. The VM parks the calling fiber until that function's
future resolves. Scripts use ordinary calls and receive `Result<T, String>`.
The script language does not yet include `async` or `.await`.

In this mode `std::thread::sleep` parks its fiber and uses a real timer. The
worker supplies the default timer. Enable `tokio-timer` to use Tokio's timer
inside a Tokio runtime. The host can replace the timer with `Engine::async_sleep`
or select virtual sleep with `Engine::virtual_async_sleep(true)`. Timeouts count
real time spent waiting. `Engine::set_interrupt` can stop either run mode at
VM checkpoints. [Tokio example](../README.md#embedding-with-an-async-host) · [Embedding API](embedding.md#async-host-functions)

### 6.1 Batteries

Library crates shipped inside hrust and written in the hrust subset itself
(`batteries/*.hrs`). Each mirrors a subset of a real crate's API, under the
real crate's name, so the same program compiled by rustc against the real
crate prints the same; `tests/batteries.rs` checks that for every program in
`tests/batteries/` (built with cargo against the real crates), and that each
battery source compiles with rustc as a library. A program that names a
battery (`serde_json::from_str`, `use serde_json::Value`) gets it loaded as an
extern crate: a root module reachable by its name from every module. Errors
and panics inside a battery name the file `<batteries>/NAME.hrs`.

- `serde_json`: `Value` (`Null`, `Bool`, `Number`, `String`, `Array`,
  `Object(Map<String, Value>)`), `Number` (`as_i64/u64/f64`, `is_*`,
  `from_f64`), `Map<K, V>` (= `BTreeMap`: sorted keys, as serde_json without
  `preserve_order`), `Error` (`line`, `column`, `classify`, `is_eof`, ...,
  serde_json's messages and positions), `from_str::<Value>`, `to_string`,
  `to_string_pretty`, `to_value` (for `Value`, numbers, `bool`, `str`/`String`,
  `Vec`, `Option`, `BTreeMap<String, T>`); `v["key"]`, `v[i]` (`Null` when
  missing), `v["key"] = x` (creates objects from `Null`), `get`, `get_mut`,
  `pointer`, `take`, `as_*` / `is_*`, `From` conversions, `Display` (compact),
  `Debug` (as serde_json's compact form). Numbers are parsed and printed as
  serde_json does (u64 / i64 / f64; `-0` is `-0.0`; floats in shortest form,
  `1e+16`). Not supported: `json!`, derive `Serialize`/`Deserialize`, typed
  `from_str::<T>` other than `Value`, `{:#}` / `{:#?}` pretty forms.
- `regex`: `Regex::new`, `is_match`, `find`, `find_iter`, `captures`,
  `captures_iter`, `replace` / `replace_all` / `replacen` (a string with `$1`,
  `$name`, `${name}`, `$$`, or a closure `|c: &Captures| -> String`), `split`,
  `splitn`, `as_str`, `captures_len`, `capture_names`, `regex::escape`;
  `Match` (`start`, `end`, `as_str`, `range`, `len`), `Captures` (`get`,
  `name`, `&c[1]`, `&c["name"]`, `expand`), `Error` (the crate's parse error
  text). Patterns compile to an NFA run by a Pike VM: linear time, no
  backtracking; leftmost-first matching and the regex 1.9 rule for empty
  matches after a match. Syntax: literals, `.`, `[..]` / `[^..]` with ranges
  and `\d \w \s`, `\d \w \s \D \W \S` (Unicode), `^ $ \A \z \b \B`, groups
  `(..)`, `(?:..)`, `(?P<n>..)`, `(?<n>..)`, flags `i m s` (`(?i)`,
  `(?i:..)`), `|`, `* + ? {n} {n,} {n,m}` and lazy forms, escapes `\n \t \r
  \x41 \x{..} \u{..}` and escaped punctuation. Not supported: `\p{..}`, POSIX
  and nested classes, `(?x)`, `RegexSet`, `RegexBuilder`, byte regexes;
  `replace*` return `String` where the crate returns `Cow<str>`: code that
  prints the result or calls `.to_string()` on it works in both.
- `std::process` (a std overlay: `std::process::X` paths, except
  `process::exit`, are served by the `std_process` battery), with std's
  signatures: `Command` (`new`, `arg`, `args`, `env`, `env_remove`,
  `env_clear`, `current_dir`, `stdin` / `stdout` / `stderr` taking
  `Stdio::inherit/piped/null` or `Stdio::from(child_stdout)`, `spawn`,
  `output`, `status`), `Child` (`stdin`, `stdout`, `stderr` fields, `id`,
  `wait`, `try_wait`, `wait_with_output`, `kill`), `ChildStdin` (`write`,
  `write_all`, `flush`), `ChildStdout` / `ChildStderr` (`read`,
  `read_to_end`, `read_to_string`), `Output`, `ExitStatus` (`success`,
  `code`, `Display`, `Debug`). Naming `std::process` needs `--allow-run`
  (H013); `--allow-run=PROG,...` limits it to programs whose name or file name
  is in the list, others get an `io::Error` of kind `PermissionDenied`
  (`hrust: program "x" is outside --allow-run="y"`). `status()` passes the
  child's output through the program's own stdout/stderr, after the text
  printed so far. Differences: hrust has no `Drop`, so dropping a
  `ChildStdin` does not close it — `wait` and `wait_with_output` close it, as
  std does before waiting; children still open when the run ends are killed
  and reaped.
- `hrust_os` (not std; an explicit battery, compiled by cargo as the
  `hrust-os` crate): what scripts need beyond std, as extension traits.
  `hrust_os::process::CommandExt` (`stderr_to_stdout`, `process_group`,
  `stdin_file`, `stdout_file`, `stderr_file`), `ChildExt` (`wait_timeout`,
  `signal`, `signal_group`, `peek_exit`, `close`), `ExitStatusExt::signal`,
  `Signal`, `pending_signal()` (with `hrust run --handle-signals`);
  `hrust_os::fs::FileLock` (advisory `flock`) and `write_atomic`. See
  [process-io.md](process-io.md).
- `std::net` (std overlay, battery `std_net`): `TcpStream::connect`
  (`"host:port"`, `(host, port)`), `read`, `read_to_end`, `read_to_string`,
  `write`, `write_all`, `flush`, `shutdown(Shutdown::..)`,
  `set_read_timeout`; client side only (no listeners). Naming
  `std::net` needs `--allow-net` (H013); `--allow-net=HOST[:PORT],...` limits
  connections, others fail with `io::Error` PermissionDenied (`hrust: host
  "x:80" is outside --allow-net="y"`). Leaf primitives `hrust_rt::tcp_*`
  (blocking: a fiber waiting on the network blocks the VM).
- `ureq` (HTTP/1.1 client, the ureq 2.x API, on `std::net`; needs
  `--allow-net`): `get`, `post`, `put`, `delete`, `head`, `patch`, `request`;
  `Request::set`, `query` (form-encoded), `call`, `send_string`, `send_bytes`;
  `Response::status`, `status_text`, `header`, `headers_names`,
  `content_type`, `charset`, `get_url`, `into_string`; 4xx/5xx are
  `Error::Status(code, response)`, transport errors `Error::Transport` with
  `kind()`. Redirects of GET/HEAD (and 303) are followed; bodies by
  `Content-Length`, chunked or until close. `https://` goes through the leaf
  primitive `hrust_rt::tls_connect` (same `--allow-net` check): hrust has no
  TLS of its own, the host supplies it — the core's `vm::Host::tls`
  (`TlsConnector`), which `hrust-cli` fills with rustls under its opt-in `tls`
  feature. For native builds, the opt-in `hrust-std-ureq/tls` feature forwards
  to `hrust-std-rt/tls`. Both use ring and Mozilla's roots from webpki-roots.
  Without a connector `https://` fails
  with an `io::Error` of kind `Unsupported`. `HRUST_TLS_TEST_ROOT` (a PEM file
  of extra trusted roots) exists for tests with a self-signed server.
- `humantime` (time formatting on std time): `format_rfc3339`,
  `format_rfc3339_seconds/millis/micros/nanos` (UTC, `Display`),
  `parse_rfc3339`, `parse_rfc3339_weak`, `TimestampError`; `format_duration`
  (`1day 2h 3m 4s 5ms`), `parse_duration` (`1h 30m`, `2days`, `1.5s`, `100ms`),
  `DurationError`. The clock is std's: `Instant`, `SystemTime` and
  `Duration` (`t + d`, `t - d`, `Instant - Instant`, `duration_since`,
  `elapsed`) run on the real clock with `--allow-time` and on the virtual
  clock without it. In the VM a time or duration is a `u64` of nanoseconds:
  `SystemTime` reaches year 2554 and `Duration` 584 years.

## 7. CLI

```
hrust run [FLAGS] FILE.hrs [ARGS...]          # check + compile + execute
hrust FILE.hrs [ARGS...]                      # the same (also a `#!` line)
hrust check [FLAGS] FILE.hrs                  # check only, exit 0/1
hrust resume [FLAGS] SNAPSHOT.hsnap [ARGS...] # continue from a snapshot (§4.1)
hrust repl                                    # interactive
```

Flags go before the file, program arguments after it (`std::env::args`):
`--max-steps N`, `--max-memory SIZE`, `--allow-read[=PATH,...]`,
`--allow-write[=PATH,...]`, `--allow-net[=HOST,...]`, `--allow-run[=PROG,...]`,
`--allow-env[=NAME,...]`, `--allow-time`, `--allow-all` (`-A`), `--epoch SECS`,
`--handle-signals`; snapshots: `--snapshot-at N`, `--snapshot-on-signal`,
`--snapshot-on-file PATH`, `--snapshot-out FILE` (default: the script or
snapshot path with `.hsnap`).

Exit codes: program's own (0 / 101 panic / `std::process::exit`), 1 check
error, 2 usage/IO error, 102 fuel exhausted, 103 memory limit, 104 stopped
for a snapshot, 105 wall-time limit (embedding).

## 8. Check errors

```
error[H003]: mismatched types: expected `i32`, found `String`
 --> prog.hrs:12:17

error[H020]: use of moved value: `s`
 --> prog.hrs:20:9

error: aborting due to 2 previous errors
```

All errors are reported, as rustc does: an error inside a function body ends
checking of that body only, the other bodies are still type-checked, and the
bodies that type-check are borrow-checked (one error per moved value and per
position). Errors in item declarations stop checking.

Syntax errors are all reported too, with rustc's recovery (and then checking
stops): delimiters are matched first (a mismatched closing delimiter is
reported at the unclosed one, an unclosed one at the end of the file, and
nothing else is parsed); an error inside `( )`, `[ ]` or `{ }` of an
argument, element, field, parameter or variant list skips to the closing
delimiter; any other error in a statement skips the rest of its block; an
error in an item skips the item; a missing `;` at the end of a line is
reported after the last token and parsing goes on as if it were there.
Errors of macro expansion (`macro_rules!` and std macros) come after the
syntax errors, as rustc expands after parsing. `tests/check` compares the
errors' number, positions and messages with rustc (`// rustc:` headers).

| code | meaning |
|------|---------|
| H001 | syntax error |
| H002 | unknown name (variable, type, function, field, variant, method) |
| H003 | mismatched types |
| H004 | wrong number of arguments / fields |
| H005 | type annotations needed |
| H006 | trait not implemented for type (`Display`, `Debug`, `PartialEq`, `Clone`, ...) |
| H007 | assignment to immutable variable / mutable borrow of immutable |
| H008 | invalid `break`/`continue`/`?`/`return` context |
| H009 | non-exhaustive or invalid pattern |
| H010 | outside the subset (generics, traits, i128, unsafe, ...); a program nesting deeper than 512 levels |
| H011 | duplicate definition |
| H012 | missing `use` for a std item |
| H013 | capability used without permission (`--allow-*`) |
| H014 | trait impl does not match the trait (missing or extra items, incompatible signature) |
| H015 | private item or module used outside its module |
| H016 | orphan rule: impl of a std trait without a program type, inherent impl on a std type (E0117, E0210, E0116, E0390) |
| H020 | use of a moved value or of a possibly uninitialized binding (E0382, E0381) |
| H021 | borrow conflict: `&mut` while borrowed, use while mutably borrowed (E0499, E0502, E0503) |
| H022 | assignment or move while borrowed (E0506, E0505) |
| H023 | reference outlives its value: `does not live long enough`, returning a reference to a local, temporary dropped while borrowed, result borrowed from a parameter its lifetime does not cover (E0597, E0515, E0716, E0621) |
| H025 | missing lifetime specifier in a return type (E0106) |
| H026 | move out of a reference, `self.field` or an index (E0507) |
| H030 | compilation took longer than `Engine::compile_timeout` (embedding) |
| H900 | internal VM error (bug in hrust) |

## 9. Tests

- `tests/programs/*.hrs` and `tests/programs/<dir>/main.hrs` (multi-file
  programs, copied as `.rs` files with the same layout) — differential: each program is compiled with
  rustc with debug assertions and overflow checks (as `.rs`) and run with
  `hrust run`; stdout must
  match byte for byte, the exit code must match, and for panics the location
  and message must match.
- `examples/*.hrs` — short examples, differential-tested the same way.
- `tests/limits.rs` (+ `tests/limits/*.hrs`) — fuel, memory, call depth.
- `tests/check/*.hrs` — expected `check` errors, all of them in order
  (`// ERROR H003 12:17` or `// ERROR H003 2:5, H020 10:20`).
- `tests/borrowck/*.hrs` — borrow-checker corpus: `// rustc: ok` or
  `// rustc: E0xxx LINE, E0yyy LINE`, checked against `rustc --emit=metadata`;
  hrust must report the same number of errors on the same lines.
