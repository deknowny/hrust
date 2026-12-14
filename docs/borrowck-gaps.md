# Borrow checker: known differences from rustc

The borrow checker (`src/borrowck.rs` over `src/mir.rs`, spec §3.2) aims to
give rustc's verdict on every program of `tests/borrowck` and to accept every
program of `tests/programs`. This file lists where it is known to differ.
**Stricter** = hrust rejects a program rustc accepts (allowed if listed here);
**more lenient** = hrust accepts a program rustc rejects (a bug to close).

## Stricter than rustc

- **Lifetime bounds** (`T: 'a`, `'a: 'b`) and variance are not checked; a
  lifetime parameter is treated as one region at every use.
- **Results of built-in methods** borrow their receiver whenever the
  signature returns a reference, an iterator or an entry (elision on
  `&self`), as rustc does for std; they never borrow their arguments.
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

- **Coherence** (E0119, spec §3.1): overlap is checked by unifying impl
  headers, as rustc does. Bounds with generic trait arguments
  (`T: Conv<i32>`) are compared by trait only, and a std-trait bound on a
  type with parameters (`Vec<U>: Display`) is assumed to possibly hold, so
  hrust may report a conflict rustc does not (stricter). `Box<T>` nested in
  a type (`Vec<Box<T>>`) is seen as `T` by the overlap check.
- **Orphan rule** (E0117, E0210, E0116, E0390): checked as rustc does. The
  order of several orphan errors of one trait follows rustc's (impls
  overlapping a generic std impl first) for the std impls hrust models
  (`From<T> for T` and for `Option`/`Box`/`Rc`/cells, `Display` for `&T`,
  `Box<T>` and `Rc<T>`, `Default` for std containers, `Iterator` for
  `&mut I` and ranges); with others the order may differ.
- **`impl Tr for &X` next to `impl Tr for X`**: the impl is chosen as rustc
  does it for generic calls (`T = &X` when a parameter typed `T` gets `&X`),
  `Tr::f(&r)` and method calls (rustc's probe order: by dereference steps of
  the receiver, by value before by reference), for non-generic impls. A
  generic `impl<T> Tr for &W<T>` next to `impl<T> Tr for W<T>` still resolves
  by declaration order. Elsewhere instances see types without references.
- **`macro_rules!`**: hygiene renames the locals a body binds in `let`, `for`,
  closure parameters and `match` arms (found by token shape); a body name that
  is not bound in the body resolves at the call site (rustc: at the
  definition, so a body using a caller's local it does not receive is an error
  there). As everywhere, `check` reports the first type error of a function
  body only, so a body with an error in an argument and another in the macro
  body gives one error where rustc gives both.
- **Syntax errors** are all reported with rustc's main recoveries (see spec
  §8); rustc has more special cases (`if` without a block, a missing `,`
  between struct fields or match arms followed by more of them, ...), where
  hrust may report a different number of errors. Messages of the form
  "expected one of ..." list rustc's tokens only where rustc's list is known
  (lists of arguments, elements, parameters, variants, statements). Lexer
  errors (an unknown character) stop at the first one. After syntax errors
  hrust does not type-check, while rustc goes on and may report name and
  type errors of the recovered program.
- **Drop order of pattern `let` bindings** (`let (tx, rx) = channel();`): MIR
  ends the bindings' storage at the end of the scope, while the compiler
  releases the destructured temporary. The cross-check
  (`compile::drop_order_tests`) compares the compiler's scope-end drops with
  MIR `StorageDead` for simple `let x = ...` bindings.

## Outside the borrow checker: known differences

- **Trait methods without the trait in scope.** A method of a trait the
  program implements (or of `hrust_os`'s extension traits) is found even when
  the trait is not imported where it is called; rustc requires the `use`
  (E0599). More lenient: a bug to close.
- **No `Drop`.** Dropping a value runs no code, so a `ChildStdin` dropped
  before the child is waited for does not close the pipe: reading the
  child's output to the end before `wait` / `wait_with_output` blocks where
  Rust would not ([process-io.md](process-io.md)). `wait` and
  `wait_with_output` close stdin, as std does.
- **Files are closed at the end of the run.** Without `Drop`, a `File` stays
  open until the program ends (a `BufReader`'s `lines()` closes it when it
  has read the file); a program that opens many files without ending can
  reach the OS's limit of open files where Rust would not.
- **`BufReader::lines` reads the rest of the file at once** (as
  `io::stdin().lines()` does), then yields the lines.
- **Paths are UTF-8.** A file name that is not valid UTF-8 (from `read_dir`)
  is converted lossily (`U+FFFD`); std keeps the bytes.
- **`==` and `Hash` of `Path` / `PathBuf` compare the text**, std compares
  components: `a//b` and `a/./b` equal `a/b` in std, not in hrust. Ordering
  (`<`, `sort`, `BTreeMap`) is by components, as std.
- **Directory iteration is eager in the VM.** `read_dir` collects entries and
  per-entry errors before it returns. Use a sort when you need stable order.
- **Methods on `Path` in a native build** use std directly. The `hrust-std`
  wrappers check `fs::read_dir`, `fs::metadata` and `File::open` against
  `--allow-read`. Native builds run with the host's permissions.
