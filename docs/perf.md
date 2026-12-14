# Performance

How hrust is measured, where the time goes, and what each optimization
step changed. The order of the work and the expected effects are in
[history/design-review-2026-11-28.md](history/design-review-2026-11-28.md) §4 (P1–P7).
No JIT and no `unsafe`; every step keeps the differential, limit and
snapshot tests green.

## Method

- `benches/*.hrs`, with the same program in `.py`, `.lua` and `.js`.
  `benches/run.py path/to/hrust 5` runs each one 5 times and reports the
  median wall time in ms, including process start. Every runtime's output is
  checked against the `rustc -O` build of the `.hrs` file.
- CI (`bench` job) runs the table on `ubuntu-latest` and `macos-latest` and
  attaches it to the run summary. The runner's CPU changes between runs, so
  compare numbers only within one run.
- CI (`profile` job) runs `fib loop structs closures sort hashmap` under
  callgrind and publishes self cost per function. For `fib` it also lists
  the hottest source lines of `src/vm.rs`. Instruction counts are stable
  across runners and are the better before/after signal.
- Local runs on a loaded developer machine are noisy. Interleave the binaries
  under comparison and take the minimum of several runs.

## Results

Linux CI runner (AMD EPYC 9V74), ms. "Before R0" is CI run
46156804162 (main after snapshots), "after R0" is run 46157930820
(PR #13). CPython, Lua and Node.js are from the "after" run.

| bench | before R0 | after R0 | CPython 3.14 | Lua 5.4 | Node.js (JIT) |
|---|---:|---:|---:|---:|---:|
| hello | 8 | 3 | 10 | 1 | 23 |
| fib | 97 | 72 | 89 | 45 | 32 |
| loop | 319 | 256 | 1150 | 168 | 53 |
| strings | 72 | 68 | 63 | 47 | 35 |
| hashmap | 109 | 107 | 76 | 12 | 52 |
| sort | 238 | 215 | 228 | 536 | 185 |
| structs | 182 | 182 | 48 | 28 | 33 |
| closures | 351 | 329 | 176 | 36 | 34 |

Callgrind instructions (Linux): fib 1.28 G → 1.06 G after P1+P2 alone
(before the start-up fix), loop 4.43 G → 3.44 G.

### After P3, P6 and method inlining (v0 reached)

Linux CI runner (AMD EPYC 9V45), ms, run 46172505433 (PR #32).

| bench | hrust | CPython 3.14 | Lua 5.4 | QuickJS | Node.js (JIT) | CPython / hrust |
|---|---:|---:|---:|---:|---:|---:|
| hello | 4 | 10 | 1 | 1 | 24 | 2.5× |
| fib | 56 | 60 | 32 | 95 | 30 | 1.1× |
| loop | 193 | 910 | 119 | 514 | 43 | 4.7× |
| strings | 23 | 48 | 37 | 30 | 31 | 2.1× |
| hashmap | 38 | 59 | 10 | 50 | 45 | 1.6× |
| sort | 73 | 203 | 546 | 422 | 153 | 2.8× |
| structs | 29 | 36 | 21 | 53 | 33 | 1.2× |
| closures | 85 | 123 | 24 | 114 | 32 | 1.5× |

Callgrind instructions (x86-64, CI `profile` job), after P5 (#20) → now
(#32): fib 1.02 G → 1.01 G, loop 2.92 G → 3.09 G, structs 1.18 G → 0.49 G,
closures 1.59 G → 1.62 G, sort 1.49 G → 0.88 G, hashmap 0.81 G → 0.46 G.
strings (not in the profile job; aarch64 callgrind locally): 1.23 G → 0.43 G.
loop grew ~5 % with the larger dispatch loop (code layout); it stays 4.7×
faster than CPython.

Still above "within 2× of Lua": hashmap (38 vs ≤ 20) and closures (85 vs
≤ 48); see "Where the time goes now".

## P3: references without allocation (lowered cases)

- **`iter_mut` loops** (#22). `for p in v.iter_mut()` over an owned local
  `Vec`/array becomes an index loop: `TakeElem` moves the element into p's
  register for the iteration, `PutElem` moves it back at the end and on
  `break`/`continue`. `v` is mutably borrowed for the loop, so the hole is
  unobservable; snapshots carry both. `AliasWalk` (`src/compile.rs`) keeps
  this sound: `p` only under a field access, `*p`, or as a receiver whose
  result (checked on `raw_ty`) holds no `&mut`; bare `p`, `&mut p.f`,
  closures, `return`/`?` and labels leaving the loop take the general path.
- **HashMap entry updates** (#27). `*m.entry(k).or_insert(d) op= x` on an
  owned local `HashMap` of integers is one native call on the map moved
  (`Take`) into its argument register: no place, no `Entry`, one lookup.
- **`v.push(x)`** (#30) on an owned local Vec: the same move-in/move-out.
- **Integer `sort`** (#30) sorts the numbers directly (u64/usize unsigned —
  this fixed sorting of u64 values above `i64::MAX`); `sort_by_key` keeps
  (key, item) pairs without a tuple per element.

## P6: formatting

`format()` appends `{}` of integers, strings, chars and bools without flags
straight into its output (integers through a two-digit table), with the
buffer sized from the literal pieces (#24). Memory accounting stays
thread-local: tests run VMs on parallel threads.

## Method inlining and the dispatch loop

- Small non-generic `&self`/`&mut self` methods with scalar results are
  compiled inline (#32): `self` is the receiver's register (an alias when it
  holds the value), parameters are fresh registers, callee locals are
  forgotten afterwards; no `return`/`?`/closures, depth ≤ 2, not recursive.
- `Call`/`CallSwap` switch base/pc/code in place instead of reloading the
  frame; `Ret` consumes the frame by value (no drop glue for
  `Extra::None`); register stores skip drop glue when the old value is a
  scalar (#22, #31).
- Float compare-and-branch (`JmpFCmp`, `JmpFCmpK`), f64 `FAdd/FSub/FMul/
  FDiv`, `FNeg` in the hot loop; `Field`/`SetField` of Int/Float fields in
  place (#22, #27).

### After P3 (map entries), P4 (borrow-by-swap) and P5 (iterator fusion)

Linux CI runner (AMD EPYC 7763), ms, run 46164236438 (PR #20). This runner
is slower than the one above and shifts the ratios (fib: 129 vs CPython
114 here, 72 vs 89 there, same bytecode), so compare within the table.

| bench | hrust | CPython 3.14 | Lua 5.4 | QuickJS | Node.js (JIT) | CPython / hrust |
|---|---:|---:|---:|---:|---:|---:|
| hello | 4 | 12 | 1 | 1 | 30 | 3.0× |
| fib | 129 | 114 | 58 | 185 | 40 | 0.9× |
| loop | 293 | 1461 | 253 | 970 | 61 | 5.0× |
| strings | 89 | 83 | 66 | 58 | 40 | 0.9× |
| hashmap | 112 | 101 | 15 | 92 | 61 | 0.9× |
| sort | 278 | 278 | 662 | 806 | 218 | 1.0× |
| structs | 192 | 59 | 35 | 108 | 41 | 0.3× |
| closures | 154 | 208 | 46 | 214 | 41 | 1.4× |

Callgrind instructions (same run): fib 1.02 G, loop 2.92 G, structs 1.18 G,
closures 1.59 G, sort 1.49 G, hashmap 0.81 G. Locally (Apple M, min of 7,
interleaved with main) P5 took closures from 259 to 130 ms and left the
other benchmarks unchanged.

## P5: iterator fusion

`(a..b)` followed by `map`/`filter` with closure literals and ending in
`sum`/`count`/`fold`/`for_each` compiles to one bytecode loop
(`Compiler::try_fuse` in `src/compile.rs`): the counter is a register, each
closure parameter is bound like a `let`, `map` bodies are compiled inline,
`filter` bodies become fused compare-and-branch to the loop's continue
label, and the consumer is an add or the `fold`/`for_each` body. Captured
variables are the enclosing function's own registers, so a `for_each` that
mutates them needs no write-back.

Conditions, otherwise the general iterator path is used: a range literal
with both bounds over an integer type; closure literals that are not
`move`, with plain binding parameters and no `return`, `?` or nested
closure; scalar items, parameters and results (`&scalar` from `filter`
counts as a scalar, it is the value itself at run time). `sum` keeps the
native's semantics (integers start at 0 with overflow checks, floats at
`-0.0`). The loop has a loop header, so a fused chain is a fuel checkpoint
and a snapshot safe point, which the native callback path is not.

## R0: what changed

- **P1, specialized scalar opcodes** (`src/specialize.rs`). A pass after
  compilation rewrites `IBin`/`IBinK`/`IBinW`/`JmpICmpNot`/`JmpICmpKNot` on
  64-bit integers into operation- and sign-specific forms (`AddU`, `SubSK`,
  `MulUK`, `RemUK`, `WAdd64`, `JmpLtS`, `JmpGeUK`, ...). Smaller integer
  types keep the generic forms. Compare-and-branch is specialized for every
  integer type: canonical values are sign- or zero-extended, so a signed
  compare is right for all types except `u64`/`usize`. The pass keeps
  instruction positions, so jump targets, spans, fuel and snapshots are
  unaffected. Overflow still panics with Rust's message; the slow path
  falls back to `int_bin`.
- **P2, cheaper calls and returns.**
  - `Ret` resets only registers that can hold heap values. The list is
    computed per function from the bytecode and the compiler's scalar
    signature (scalar parameters and return type); for `fib` it is empty.
    Previously `Ret` scanned every register.
  - `Frame` uses `u32` for pc/base/ret and holds the closure only when the
    closure writes its captures back.
  - `CallValue` on a fn item or closure in a register is handled inline in
    the dispatch loop.
- **Codegen.** `x.wrapping_add(y)` is one instruction on the operands' own
  registers (it used to be two argument moves plus the op). A `&mut self`
  call on a local of type `&mut T` passes the reference itself, not a
  reference to the local's slot.
- **Start-up.** The lexer matched punctuation by allocating a `Vec<char>` per
  candidate per character. Fixing that made it 10× faster, and the
  built-in signature table now parses as one block. `hello` went from 8 to
  3 ms; this shows in every benchmark.

## Where the time goes now

- **All tasks.** The dispatch `match` is ~20 % of instructions and slice
  bounds checks on registers ~13–15 %; both are the price of safe Rust
  (no unchecked indexing, no tail-call threading). Fewer opcodes per unit
  of work (fusion, inlining) is what still pays.
- **closures** (85 vs Lua×2 ≤ 48). The fused chains are plain loops; what
  remains is `apply(|x| ..)`, a generic function calling its closure through
  `CallValue` 1M times. Next: inline literal closures passed to generic
  functions (monomorphized `F`), and extend fusion to `collect`, `for` over
  adapters, `enumerate`/`zip`.
- **hashmap** (38 vs ≤ 20). The update loop is one native call; the lookup
  loop pays an `Option` allocation per hit for `if let Some(v) = m.get(&k)`.
  Lua's tables are native; getting to 2× would need P7 and a flatter `HMap`.
- **fib** (1.1× CPython, runner-dependent). Calls: frame push/pop, fuel at
  entry, register clearing. P7 (unboxed scalar registers) is the remaining
  lever.
- Natives still compare `Value::Int` as `i64`: `max`/`min`, `sort_by_key`
  with u64 keys above `i64::MAX` and BTreeMap order of such keys are wrong
  (pre-existing; `sort` is fixed).
