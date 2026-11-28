# Borrow checker: known differences from rustc

The borrow checker (`src/borrowck.rs` over `src/mir.rs`, spec §3.2) aims to
give rustc's verdict on every program of `tests/borrowck` and to accept every
program of `tests/programs`. This file lists where it is known to differ.
**Stricter** = hrust rejects a program rustc accepts (allowed if listed here);
**more lenient** = hrust accepts a program rustc rejects (a bug to close).

## Stricter than rustc

- **Lifetimes in signatures are not read yet.** A method result borrows its
  `&self` / `&mut self` receiver whenever the declared return type contains a
  reference (lifetime elision). A signature like
  `fn next(&mut self) -> Option<&'a str>`, whose result borrows `'a` data and
  not the receiver, keeps the receiver borrowed while the result lives.
- **Free functions returning references** borrow from all reference arguments,
  even when explicit lifetimes tie the result to only one of them.
- **Enum variants share places**: a binding from one variant's field and a
  different variant's field at the same index count as the same place.
- **Generic return types** (`T`, `V`) are assumed to possibly hold the loans
  of the arguments that flow into them, except for calls of closure values
  (`F: Fn(&K) -> V`), whose results hold only the closure's captures.

## More lenient than rustc

- **`&mut` references are treated as `Copy`** when used by value. rustc
  inserts implicit reborrows in most of these positions; `let a = r; let b = r;`
  with `r: &mut T` is accepted by hrust and rejected by rustc (E0382).
- **Closure captures** are by shared or mutable reference (non-`move`) or by
  value (`move`). A non-`move` closure that consumes a captured variable
  (rustc captures it by value) is modelled as borrowing it.
- **Struct update syntax** `S { a, ..base }` reads `base` instead of moving its
  remaining non-`Copy` fields.
- **Or-patterns** bind from their first alternative.
- **Reference levels inside built-in containers** are partly lost when a
  reference is stored in a type variable that was first bound to the value
  type (e.g. `Vec<&T>` built through some adapters); loans then do not flow.

## Other differences

- **Coherence**: overlapping trait impls (E0119) are rejected only when the
  self types are identical; otherwise the first matching impl wins.
- **Drop order of pattern `let` bindings** (`let (tx, rx) = channel();`): MIR
  ends the bindings' storage at the end of the scope, while the compiler
  releases the destructured temporary. The cross-check
  (`compile::drop_order_tests`) compares the compiler's scope-end drops with
  MIR `StorageDead` for simple `let x = ...` bindings.
