# Performance

How hrust is measured, where the time goes, and what each optimization
step changed. The order of the work and the expected effects are in
[design-review-2026-11-28.md](design-review-2026-11-28.md) §4 (P1–P7).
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

- **fib, loop.** The dispatch `match` is ~18 % of fib's instructions, and
  slice bounds checks (`st[..]`, `code[pc]`) are ~13 %. Next: P7, unboxed
  scalar registers, only if the targets are still missed after P3–P5.
- **structs** (3.8× CPython). `p.step()` on `iter_mut` items goes through
  `Value::Ref(Rc<Place>)`. Every field read walks the place, every field
  store walks it twice (`is_flat` plus `with_place`), and every iteration
  allocates a `Place` and its path. Next: P3 (references without
  allocation: compact local/index/field reference variants) and P4
  (borrow-by-swap for `&mut self` methods).
- **closures** (1.4× faster than CPython after P5). The fused chains are
  now plain loops; what remains is `apply(|x| ..)`, a generic function
  calling its closure argument through `CallValue` 1M times. Closures
  called by natives outside fused chains (non-literal closures, `collect`,
  `for` over adapters, `enumerate`/`zip`) still re-enter the dispatch loop
  through `call_value` for every element.
- **hashmap** (1.4× CPython). Value hashing and the entry API go through
  `PathElem::Key` places, with repeated hashing. Next: P3 (`Entry` holds the
  slot index).
- **strings** (1.1× CPython). `format!` builds intermediate `String`s, and
  memory accounting uses a thread-local per allocation. Next: P6.
- **sort** already beats CPython. `Value::cmp` dominates; the key closures
  of `sort_by_key` pay the same native → closure cost as above.
