//! Borrow checker over MIR-lite (`mir.rs`), in the spirit of NLL.
//!
//! - **Moves**: a forward "maybe moved / uninitialized" analysis over place
//!   paths: use after move (H020, E0382), use of an uninitialized binding
//!   (H020, E0381), moving out of a reference or an index (H026, E0507).
//! - **Loans**: every `&place` / `&mut place` is a loan. A forward analysis
//!   tracks which loans each local's value may hold (through copies, calls by
//!   their signatures, aggregates, closures, and `&mut` arguments that store
//!   loans). A loan is live where a live local holds it, so borrows end at
//!   their last use, as with NLL.
//! - **Conflicts** at each access against the live loans on overlapping
//!   places: `&mut` while borrowed and reads while mutably borrowed (H021,
//!   E0499/E0502/E0503), assignments and moves while borrowed (H022,
//!   E0506/E0505).
//! - **Outlives**: a live loan on a local whose storage ends (H023, E0597; for
//!   temporaries E0716) and a returned loan on a local (H023, E0515).

use crate::diag::{Diag, Pos};
use crate::mir::*;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct BitSet {
    w: Vec<u64>,
}

impl BitSet {
    fn new(n: usize) -> BitSet {
        BitSet { w: vec![0; n.div_ceil(64)] }
    }
    fn insert(&mut self, i: usize) {
        self.w[i / 64] |= 1 << (i % 64);
    }
    fn remove(&mut self, i: usize) {
        self.w[i / 64] &= !(1 << (i % 64));
    }
    fn contains(&self, i: usize) -> bool {
        self.w[i / 64] & (1 << (i % 64)) != 0
    }
    fn union(&mut self, o: &BitSet) -> bool {
        let mut changed = false;
        for (a, b) in self.w.iter_mut().zip(o.w.iter()) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
    fn clear(&mut self) {
        self.w.iter_mut().for_each(|x| *x = 0);
    }
    /// The members, in order; zero words cost one test each.
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.w.iter().enumerate().filter(|(_, &x)| x != 0).flat_map(|(k, &x)| Bits { w: x, base: k * 64 })
    }
    fn is_empty(&self) -> bool {
        self.w.iter().all(|&x| x == 0)
    }
}

/// The set bits of one word.
struct Bits {
    w: u64,
    base: usize,
}

impl Iterator for Bits {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.w == 0 {
            return None;
        }
        let b = self.w.trailing_zeros() as usize;
        self.w &= self.w - 1;
        Some(self.base + b)
    }
}

#[derive(Clone, Debug)]
struct Loan {
    place: Place,
    mutable: bool,
    pos: Pos,
    /// not a borrow: marks values derived from reference parameter `k`
    origin: Option<usize>,
}

#[derive(Clone, PartialEq, Debug)]
struct MovePath {
    place: Place,
    uninit: bool,
}

#[derive(Clone, PartialEq, Debug)]
struct State {
    holds: Vec<BitSet>,
    /// maybe-moved / uninitialized places, by their local (a place overlaps
    /// only places of its own local; one list per local keeps long bodies
    /// linear)
    moved: Vec<Vec<MovePath>>,
    /// loans in scope: created and not killed since (assigning a whole local
    /// kills the loans of places based on it, as rustc's `kill_borrows_on_place`:
    /// `row = next()` ends the loans of `*row` taken through its old value)
    valid: BitSet,
}

impl State {
    fn join(&mut self, o: &State) -> bool {
        let mut changed = false;
        for (a, b) in self.holds.iter_mut().zip(o.holds.iter()) {
            changed |= a.union(b);
        }
        changed |= self.valid.union(&o.valid);
        for (mine, theirs) in self.moved.iter_mut().zip(o.moved.iter()) {
            for m in theirs {
                if !mine.contains(m) {
                    mine.push(m.clone());
                    changed = true;
                }
            }
        }
        changed
    }
}

/// `a` and `b` name overlapping memory (one is a prefix of the other).
fn overlap(a: &Place, b: &Place) -> bool {
    a.local == b.local && a.proj.iter().zip(b.proj.iter()).all(|(x, y)| x == y)
}

fn is_prefix(a: &Place, b: &Place) -> bool {
    a.local == b.local && a.proj.len() <= b.proj.len() && a.proj.iter().zip(b.proj.iter()).all(|(x, y)| x == y)
}

fn succs(t: &Term) -> Vec<Bb> {
    match t {
        Term::Goto(b) => vec![*b],
        Term::Branch(bs) => bs.clone(),
        Term::Return { .. } | Term::Unreachable => vec![],
    }
}

/// The locals whose liveness `live_step` may change for `s`.
fn live_touched(s: &Stmt) -> Vec<usize> {
    let mut out = Vec::new();
    match s {
        Stmt::Assign { dst, rv, .. } => {
            out.push(dst.local as usize);
            out.extend(rv_places(rv).into_iter().map(|p| p.local as usize));
            if let Rvalue::Op { base, .. } = rv {
                out.extend(base.iter().map(|l| *l as usize));
            }
        }
        Stmt::Read { place, .. } => out.push(place.local as usize),
        Stmt::Flow { .. } => {}
        Stmt::Dead { local, .. } => out.push(*local as usize),
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn rv_places(rv: &Rvalue) -> Vec<&Place> {
    match rv {
        Rvalue::Use(u) => u.place().into_iter().collect(),
        Rvalue::Ref { place, .. } => vec![place],
        Rvalue::Op { ops, .. } => ops.iter().filter_map(|u| u.place()).collect(),
    }
}

struct Checker<'a> {
    b: &'a Body,
    loans: Vec<Loan>,
    /// loan id of the `Ref` assignment at (block, statement)
    loan_at: std::collections::HashMap<(Bb, usize), usize>,
    /// loans by the local of their place
    loans_of: Vec<Vec<usize>>,
    errors: Vec<Diag>,
    closure: bool,
}

/// Check every body; the first error (bodies in order, earliest position) is returned.
/// Check every body; all errors are reported (bodies in order, each sorted by
/// position), one per moved value and one per position, as rustc does.
pub fn check(bodies: &[Body]) -> Result<(), Diag> {
    let mut all = Vec::new();
    for b in bodies {
        if crate::budget::exceeded() {
            break;
        }
        let mut c = Checker {
            b,
            loans: vec![],
            loan_at: Default::default(),
            loans_of: vec![],
            errors: vec![],
            closure: b.name.starts_with("<closure"),
        };
        c.run();
        let mut errs = c.errors;
        errs.sort_by_key(|d| (d.pos.file, d.pos.line, d.pos.col));
        for e in errs {
            if !all.iter().any(|x: &Diag| x.pos == e.pos || (x.code == e.code && x.msg == e.msg && e.code == "H020")) {
                all.push(e);
            }
        }
    }
    match Diag::many(all) {
        Some(d) => Err(d),
        None => Ok(()),
    }
}

impl Checker<'_> {
    fn name(&self, p: &Place) -> String {
        let n = self.b.locals[p.local as usize].name.clone().unwrap_or_else(|| "value".into());
        if p.proj.iter().all(|x| matches!(x, Proj::Field(_))) && !p.proj.is_empty() {
            format!("{} (part)", n)
        } else {
            n
        }
    }

    fn err(&mut self, code: &'static str, msg: String, pos: Pos) {
        self.errors.push(Diag::new(code, msg, pos));
    }

    fn run(&mut self) {
        let b = self.b;
        let nb = b.blocks.len();
        let nl = b.locals.len();
        for (bi, blk) in b.blocks.iter().enumerate() {
            for (si, s) in blk.stmts.iter().enumerate() {
                if let Stmt::Assign { rv: Rvalue::Ref { mutable, place, pos }, .. } = s {
                    self.loan_at.insert((bi as Bb, si), self.loans.len());
                    self.loans.push(Loan { place: place.clone(), mutable: *mutable, pos: *pos, origin: None });
                }
            }
        }
        // origins of reference parameters, when the signature says what the result may borrow
        let mut origins = Vec::new();
        if b.ret_allowed.is_some() {
            let args: Vec<usize> = b.locals.iter().enumerate().filter(|(_, d)| d.arg).map(|(i, _)| i).collect();
            for (k, l) in args.into_iter().enumerate() {
                if b.locals[l].may_ref {
                    origins.push((l, self.loans.len()));
                    self.loans.push(Loan {
                        place: Place { local: l as Local, proj: vec![Proj::Deref] },
                        mutable: false,
                        pos: Pos::default(),
                        origin: Some(k),
                    });
                }
            }
        }
        let nloans = self.loans.len();
        self.loans_of = vec![vec![]; nl];
        for (i, lo) in self.loans.iter().enumerate() {
            self.loans_of[lo.place.local as usize].push(i);
        }
        // ---------------- liveness (backward)
        let mut live_in = vec![BitSet::new(nl); nb];
        loop {
            if crate::budget::exceeded() {
                return;
            }
            let mut changed = false;
            for bi in (0..nb).rev() {
                let mut live = self.live_out(bi, &live_in, nl);
                for s in b.blocks[bi].stmts.iter().rev() {
                    self.live_step(s, &mut live);
                }
                if live != live_in[bi] {
                    live_in[bi] = live;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // ---------------- forward: holds and moves
        let mut init = State { holds: vec![BitSet::new(nloans); nl], moved: vec![vec![]; nl], valid: BitSet::new(nloans) };
        for (l, id) in &origins {
            init.holds[*l].insert(*id);
        }
        for (l, d) in b.locals.iter().enumerate() {
            if !d.arg {
                init.moved[l].push(MovePath { place: Place::local(l as Local), uninit: true });
            }
        }
        let mut entry: Vec<Option<State>> = vec![None; nb];
        entry[0] = Some(init);
        // A straight-line sequence of fallible calls has two new blocks per
        // '?'. Keeping a full locals × loans and moves state at every entry
        // would make even this simple case quadratic in memory. When block
        // order is topological, all predecessors have already contributed
        // by the time we reach a block. Check it once and release its state.
        if b.blocks.iter().enumerate().all(|(i, block)| succs(&block.term).iter().all(|&t| t as usize > i)) {
            for bi in 0..nb {
                let Some(mut st) = entry[bi].take() else { continue };
                self.check_block(bi, &mut st, &live_in);
                for t in succs(&b.blocks[bi].term) {
                    match &mut entry[t as usize] {
                        Some(e) => {
                            e.join(&st);
                        }
                        slot => *slot = Some(st.clone()),
                    }
                }
            }
            return;
        }

        // Back edges require the fixed point before diagnostics.
        let mut work: Vec<usize> = vec![0];
        while let Some(bi) = work.pop() {
            if crate::budget::exceeded() {
                return;
            }
            let mut st = entry[bi].clone().unwrap();
            for (si, s) in b.blocks[bi].stmts.iter().enumerate() {
                self.transfer(bi as Bb, si, s, &mut st);
            }
            for t in succs(&b.blocks[bi].term) {
                let t = t as usize;
                let changed = match &mut entry[t] {
                    Some(e) => e.join(&st),
                    None => {
                        entry[t] = Some(st.clone());
                        true
                    }
                };
                if changed && !work.contains(&t) {
                    work.push(t);
                }
            }
        }
        for (bi, e) in entry.into_iter().enumerate() {
            if let Some(mut st) = e {
                self.check_block(bi, &mut st, &live_in);
            }
        }
    }

    fn check_block(&mut self, bi: usize, st: &mut State, live_in: &[BitSet]) {
        let b = self.b;
        let nl = b.locals.len();
        // live sets after each statement: the backward pass keeps only what
        // each statement changes, and the forward pass replays it (a copy of
        // the set per statement made long bodies quadratic)
        let stmts = &b.blocks[bi].stmts;
        let mut deltas: Vec<Vec<usize>> = Vec::with_capacity(stmts.len());
        let mut live = self.live_out(bi, live_in, nl);
        for s in stmts.iter().rev() {
            let touched = live_touched(s);
            let before: Vec<bool> = touched.iter().map(|&l| live.contains(l)).collect();
            self.live_step(s, &mut live);
            deltas.push(touched.into_iter().zip(before).filter(|&(l, was)| live.contains(l) != was).map(|(l, _)| l).collect());
        }
        deltas.reverse();
        // `live` is now the set before the first statement
        for (si, s) in stmts.iter().enumerate() {
            if crate::budget::exceeded() {
                return;
            }
            // after statement si = before it, with its changes undone
            for &l in &deltas[si] {
                if live.contains(l) {
                    live.remove(l);
                } else {
                    live.insert(l);
                }
            }
            self.check_stmt(s, st, &live);
            self.transfer(bi as Bb, si, s, st);
            if let (Stmt::Assign { dst, pos, .. }, Some(allowed)) = (s, &b.ret_allowed) {
                if dst.local == RET {
                    // the result borrows from a parameter the signature does not allow
                    let bad = st.holds[RET as usize]
                        .iter()
                        .find_map(|l| self.loans[l].origin.filter(|k| !allowed.get(*k).cloned().unwrap_or(true)));
                    if let Some(k) = bad {
                        let pl = b.locals.iter().filter(|d| d.arg).nth(k).and_then(|d| d.name.clone()).unwrap_or_default();
                        self.err("H023", format!("lifetime may not live long enough: the result borrows from `{}`, which the signature's return lifetime does not cover", pl), *pos);
                    }
                }
            }
        }
        if let Term::Return { pos } = &b.blocks[bi].term {
            for l in st.holds[RET as usize].iter() {
                let loan = &self.loans[l];
                let root = &b.locals[loan.place.local as usize];
                if loan.place.through_deref() || (self.closure && root.arg) || root.promoted {
                    continue;
                }
                let what = if root.temp { "a temporary value".to_string() } else { format!("local variable `{}`", self.name(&loan.place)) };
                self.err("H023", format!("cannot return reference to {} (it is dropped when the function returns)", what), *pos);
                break;
            }
        }
    }

    fn live_out(&self, bi: usize, live_in: &[BitSet], nl: usize) -> BitSet {
        let mut live = BitSet::new(nl);
        let t = &self.b.blocks[bi].term;
        for s in succs(t) {
            live.union(&live_in[s as usize]);
        }
        if let Term::Return { .. } = t {
            live.insert(RET as usize);
        }
        live
    }

    fn live_step(&self, s: &Stmt, live: &mut BitSet) {
        match s {
            Stmt::Assign { dst, rv, .. } => {
                if dst.proj.is_empty() {
                    live.remove(dst.local as usize);
                } else if dst.proj.contains(&Proj::Deref) {
                    live.insert(dst.local as usize);
                }
                for p in rv_places(rv) {
                    live.insert(p.local as usize);
                }
                if let Rvalue::Op { base, .. } = rv {
                    for l in base {
                        live.insert(*l as usize);
                    }
                }
            }
            Stmt::Read { place, .. } => live.insert(place.local as usize),
            Stmt::Flow { .. } => {}
            Stmt::Dead { local, .. } => live.remove(*local as usize),
        }
    }

    fn transfer(&self, bi: Bb, si: usize, s: &Stmt, st: &mut State) {
        match s {
            Stmt::Assign { dst, rv, .. } => {
                let nloans = self.loans.len();
                let mut val = BitSet::new(nloans);
                match rv {
                    Rvalue::Use(u) => {
                        if let Some(p) = u.place() {
                            val.union(&st.holds[p.local as usize]);
                        }
                    }
                    Rvalue::Ref { place, .. } => {
                        if let Some(&l) = self.loan_at.get(&(bi, si)) {
                            val.insert(l);
                        }
                        val.union(&st.holds[place.local as usize]);
                    }
                    Rvalue::Op { ops, flow, base } => {
                        for &i in flow {
                            if let Some(p) = ops.get(i).and_then(|u| u.place()) {
                                val.union(&st.holds[p.local as usize]);
                            }
                        }
                        for l in base {
                            val.union(&st.holds[*l as usize]);
                        }
                    }
                }
                let moves: Vec<Place> = match rv {
                    Rvalue::Use(Use { op: Operand::Move(p), .. }) => vec![p.clone()],
                    Rvalue::Op { ops, .. } => ops
                        .iter()
                        .filter_map(|u| match &u.op {
                            Operand::Move(p) => Some(p.clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => vec![],
                };
                for p in moves {
                    if !p.through_deref() {
                        let l = p.local as usize;
                        let mp = MovePath { place: p, uninit: false };
                        if !st.moved[l].contains(&mp) {
                            st.moved[l].push(mp);
                        }
                    }
                }
                if !self.b.locals[dst.local as usize].may_ref {
                    val.clear();
                }
                if dst.proj.is_empty() {
                    for &i in &self.loans_of[dst.local as usize] {
                        st.valid.remove(i);
                    }
                }
                if let Some(&l) = self.loan_at.get(&(bi, si)) {
                    st.valid.insert(l);
                }
                if dst.proj.is_empty() {
                    st.holds[dst.local as usize] = val;
                    st.moved[dst.local as usize].clear();
                } else {
                    st.holds[dst.local as usize].union(&val);
                    st.moved[dst.local as usize].retain(|m| !is_prefix(dst, &m.place));
                }
            }
            Stmt::Flow { via, from } => {
                let mut add = Vec::new();
                for l in st.holds[*via as usize].iter() {
                    let loan = &self.loans[l];
                    let d = &self.b.locals[loan.place.local as usize];
                    let can_hold = if loan.place.proj.contains(&Proj::Deref) { d.pointee_may_ref } else { d.may_ref };
                    if loan.mutable && can_hold {
                        add.push(loan.place.local);
                    }
                }
                for t in add {
                    for f in from {
                        let h = st.holds[*f as usize].clone();
                        st.holds[t as usize].union(&h);
                    }
                }
            }
            Stmt::Dead { local, .. } => {
                st.holds[*local as usize].clear();
                st.moved[*local as usize] = vec![MovePath { place: Place::local(*local), uninit: true }];
            }
            Stmt::Read { .. } => {}
        }
    }

    /// Loans held by locals that are live after the statement (`skip`: overwritten by it).
    fn active(&self, st: &State, after: &BitSet, skip: Option<Local>) -> Vec<usize> {
        if st.valid.is_empty() {
            return vec![];
        }
        let mut acc = BitSet::new(self.loans.len());
        for v in after.iter() {
            if Some(v as Local) != skip {
                acc.union(&st.holds[v]);
            }
        }
        acc.iter().filter(|l| self.loans[*l].origin.is_none() && st.valid.contains(*l)).collect()
    }

    fn check_moved(&mut self, st: &State, p: &Place, pos: Pos) {
        for m in &st.moved[p.local as usize] {
            if overlap(&m.place, p) {
                let n = self.name(&m.place);
                if m.uninit {
                    if !self.b.locals[m.place.local as usize].temp {
                        self.err("H020", format!("used binding `{}` isn't initialized", n), pos);
                    }
                } else {
                    self.err("H020", format!("use of moved value: `{}`", n), pos);
                }
                return;
            }
        }
    }

    fn check_stmt(&mut self, s: &Stmt, st: &State, after: &BitSet) {
        match s {
            Stmt::Assign { dst, rv, pos } => {
                let skip = if dst.proj.is_empty() { Some(dst.local) } else { None };
                let act = self.active(st, after, skip);
                let uses: Vec<(Place, bool, Pos)> = match rv {
                    Rvalue::Use(u) => u.place().map(|p| (p.clone(), matches!(u.op, Operand::Move(_)), u.pos)).into_iter().collect(),
                    Rvalue::Op { ops, .. } => {
                        ops.iter().filter_map(|u| u.place().map(|p| (p.clone(), matches!(u.op, Operand::Move(_)), u.pos))).collect()
                    }
                    Rvalue::Ref { .. } => vec![],
                };
                for (p, is_move, upos) in &uses {
                    self.check_moved(st, p, *upos);
                    if *is_move {
                        if p.through_deref() {
                            self.err(
                                "H026",
                                format!("cannot move out of `{}`, which is behind a reference or an index", self.name(p)),
                                *upos,
                            );
                            continue;
                        }
                        for &l in &act {
                            if overlap(&self.loans[l].place, p) {
                                self.err("H022", format!("cannot move out of `{}` because it is borrowed", self.name(p)), *upos);
                                break;
                            }
                        }
                    } else {
                        for &l in &act {
                            if self.loans[l].mutable && overlap(&self.loans[l].place, p) {
                                self.err("H021", format!("cannot use `{}` because it is mutably borrowed", self.name(p)), *upos);
                                break;
                            }
                        }
                    }
                }
                if let Rvalue::Ref { mutable, place, pos: bpos } = rv {
                    self.check_moved(st, place, *bpos);
                    for &l in &act {
                        let lo = &self.loans[l];
                        if overlap(&lo.place, place) && (*mutable || lo.mutable) {
                            let msg = match (*mutable, lo.mutable) {
                                (true, true) => format!("cannot borrow `{}` as mutable more than once at a time", self.name(place)),
                                (true, false) => {
                                    format!("cannot borrow `{}` as mutable because it is also borrowed as immutable", self.name(place))
                                }
                                _ => format!("cannot borrow `{}` as immutable because it is also borrowed as mutable", self.name(place)),
                            };
                            self.err("H021", msg, *bpos);
                            break;
                        }
                    }
                }
                // the write
                if !dst.proj.is_empty() {
                    // writing into a moved-out value
                    for m in &st.moved[dst.local as usize] {
                        if m.place.local == dst.local && is_prefix(&m.place, dst) && m.place.proj.len() < dst.proj.len() && !m.uninit {
                            let n = self.name(&m.place);
                            self.err("H020", format!("assign to part of moved value: `{}`", n), *pos);
                            break;
                        }
                    }
                }
                let wact = self.active(st, after, None);
                for &l in &wact {
                    let lp = &self.loans[l].place;
                    // an assignment is a shallow write: it does not reach through a
                    // reference, so a loan of `*dst` (or `*dst.f`) does not conflict
                    let behind_ref = lp.local == dst.local
                        && lp.proj.len() > dst.proj.len()
                        && is_prefix(dst, lp)
                        && lp.proj[dst.proj.len()] == Proj::Deref;
                    if overlap(lp, dst) && !behind_ref && !self.b.locals[dst.local as usize].temp {
                        let lp = self.loans[l].place.clone();
                        self.err("H022", format!("cannot assign to `{}` because it is borrowed", self.name(&lp)), *pos);
                        break;
                    }
                }
            }
            Stmt::Read { place, pos } => {
                self.check_moved(st, place, *pos);
                let act = self.active(st, after, None);
                for &l in &act {
                    if self.loans[l].mutable && overlap(&self.loans[l].place, place) {
                        self.err("H021", format!("cannot use `{}` because it is mutably borrowed", self.name(place)), *pos);
                        break;
                    }
                }
            }
            Stmt::Dead { local, .. } => {
                let act = self.active(st, after, Some(*local));
                for l in act {
                    let lo = &self.loans[l];
                    if lo.place.local == *local && !lo.place.through_deref() {
                        let (pos, temp) = (lo.pos, self.b.locals[*local as usize].temp);
                        let msg = if temp {
                            "temporary value dropped while borrowed (consider a `let` binding)".to_string()
                        } else {
                            format!("`{}` does not live long enough", self.name(&Place::local(*local)))
                        };
                        self.err("H023", msg, pos);
                        break;
                    }
                }
            }
            Stmt::Flow { .. } => {}
        }
    }
}
