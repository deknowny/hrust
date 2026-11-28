//! Match exhaustiveness (usefulness algorithm over constructors).
//!
//! Biased towards acceptance: when a case is not modelled precisely (slices
//! with rest patterns, floats, strings), the check over-approximates coverage so
//! that it never rejects a match that rustc accepts.

use crate::ast::*;
use crate::check::{variant_field_tys, AdtDef, Res, Tables, VariantRef};
use crate::types::{Con, IntTy, Ty};

#[derive(Clone, Debug)]
pub enum SP {
    Wild,
    Ctor(u32, Vec<SP>),
    /// literal or range over an infinite-ish domain: (lo, hi) inclusive when known
    Lit(Option<(i128, i128)>),
    Or(Vec<SP>),
}

pub struct Ex<'a> {
    pub adts: &'a [AdtDef],
    pub t: &'a Tables,
}

fn lit_value(e: &Expr) -> Option<i128> {
    match &e.kind {
        ExprKind::Lit(Lit::Int(v, _)) => Some(*v as i128),
        ExprKind::Lit(Lit::Char(c)) => Some(*c as i128),
        ExprKind::Lit(Lit::Byte(b)) => Some(*b as i128),
        ExprKind::Unary(UnOp::Neg, x) => lit_value(x).map(|v| -v),
        _ => None,
    }
}

fn domain(t: &Ty) -> Option<(i128, i128)> {
    match t {
        Ty::Int(i) => Some((IntTy::min(*i), IntTy::max(*i))),
        Ty::Char => Some((0, char::MAX as i128)),
        _ => None,
    }
}

impl Ex<'_> {
    /// Constructors of a type: (arity field types per constructor), or None for infinite domains.
    fn ctors(&self, t: &Ty) -> Option<Vec<Vec<Ty>>> {
        match t {
            Ty::Bool => Some(vec![vec![], vec![]]),
            Ty::Tuple(ts) => Some(vec![ts.clone()]),
            Ty::App(Con::Option, a) => Some(vec![vec![], vec![a[0].clone()]]),
            Ty::App(Con::Result, a) => Some(vec![vec![a[0].clone()], vec![a[1].clone()]]),
            Ty::App(Con::Ordering, _) => Some(vec![vec![], vec![], vec![]]),
            Ty::Adt(a) => Some(self.adts[*a as usize].variants.iter().map(|v| v.fields.iter().map(|f| f.1.clone()).collect()).collect()),
            Ty::Inst(a, args) => {
                Some((0..self.adts[*a as usize].variants.len()).map(|i| variant_field_tys(self.adts, *a, i as u32, args)).collect())
            }
            _ => None,
        }
    }

    pub fn lower(&self, p: &Pat, t: &Ty) -> SP {
        match &p.kind {
            PatKind::Wild | PatKind::Rest => SP::Wild,
            PatKind::Ident { sub, .. } => match self.t.res.get(&p.id) {
                Some(r) => self.lower_res(r, &[], t),
                None => match sub {
                    Some(s) => self.lower(s, t),
                    None => SP::Wild,
                },
            },
            PatKind::Ref(inner, _) => self.lower(inner, t),
            PatKind::Lit(e) => match (&e.kind, t) {
                (ExprKind::Lit(Lit::Bool(b)), _) => SP::Ctor(*b as u32, vec![]),
                _ => SP::Lit(lit_value(e).map(|v| (v, v))),
            },
            PatKind::Range(lo, hi, incl) => {
                let d = domain(t);
                let l = match lo {
                    Some(e) => lit_value(e),
                    None => d.map(|x| x.0),
                };
                let h = match hi {
                    Some(e) => lit_value(e).map(|v| if *incl { v } else { v - 1 }),
                    None => d.map(|x| x.1),
                };
                match (l, h) {
                    (Some(l), Some(h)) => SP::Lit(Some((l, h))),
                    _ => SP::Lit(None),
                }
            }
            PatKind::Tuple(ps) => {
                let ts = match t {
                    Ty::Tuple(ts) => ts.clone(),
                    _ => return SP::Wild,
                };
                SP::Ctor(0, self.seq(ps, &ts))
            }
            PatKind::Path(_) => match self.t.res.get(&p.id) {
                Some(r) => self.lower_res(r, &[], t),
                None => SP::Wild,
            },
            PatKind::TupleStruct(_, ps) => match self.t.res.get(&p.id) {
                Some(r) => self.lower_res(r, ps, t),
                None => SP::Wild,
            },
            PatKind::Struct(_, fps, _) => match self.t.res.get(&p.id) {
                Some(r) => {
                    let (tag, var) = match r {
                        Res::Variant(VariantRef::Adt(a, i)) => (*i, &self.adts[*a as usize].variants[*i as usize]),
                        Res::StructCtor(a) => (0, &self.adts[*a as usize].variants[0]),
                        _ => return SP::Wild,
                    };
                    let subs = var
                        .fields
                        .iter()
                        .map(|(n, ft)| match fps.iter().find(|(fname, _)| fname == n) {
                            Some((_, fp)) => self.lower(fp, ft),
                            None => SP::Wild,
                        })
                        .collect();
                    SP::Ctor(tag, subs)
                }
                None => SP::Wild,
            },
            PatKind::Or(ps) => SP::Or(ps.iter().map(|x| self.lower(x, t)).collect()),
            PatKind::Slice(ps) => {
                let has_rest = ps.iter().any(|x| {
                    matches!(x.kind, PatKind::Rest)
                        || matches!(&x.kind, PatKind::Ident { sub: Some(s), .. } if matches!(s.kind, PatKind::Rest))
                });
                if has_rest && ps.len() == 1 {
                    SP::Wild
                } else {
                    // slices are not modelled precisely: a slice pattern with `..` is treated as covering
                    if has_rest {
                        SP::Wild
                    } else {
                        SP::Lit(None)
                    }
                }
            }
        }
    }

    fn seq(&self, ps: &[Pat], ts: &[Ty]) -> Vec<SP> {
        let rest = ps.iter().position(|x| matches!(x.kind, PatKind::Rest));
        let mut out = vec![SP::Wild; ts.len()];
        match rest {
            None => {
                for (i, (p, t)) in ps.iter().zip(ts.iter()).enumerate() {
                    out[i] = self.lower(p, t);
                }
            }
            Some(r) => {
                for i in 0..r {
                    out[i] = self.lower(&ps[i], &ts[i]);
                }
                let after = ps.len() - r - 1;
                for j in 0..after {
                    let k = ts.len() - after + j;
                    out[k] = self.lower(&ps[r + 1 + j], &ts[k]);
                }
            }
        }
        out
    }

    fn lower_res(&self, r: &Res, ps: &[Pat], t: &Ty) -> SP {
        let fields: Vec<Ty> = match r {
            Res::Variant(VariantRef::Adt(a, i)) => variant_field_tys(self.adts, *a, *i, inst_args(t)),
            Res::StructCtor(a) => variant_field_tys(self.adts, *a, 0, inst_args(t)),
            Res::Variant(VariantRef::Builtin(_, i)) => match (t, i) {
                (Ty::App(Con::Option, a), 1) => vec![a[0].clone()],
                (Ty::App(Con::Result, a), k) => vec![a[*k as usize].clone()],
                _ => vec![],
            },
            Res::Const(_) | Res::NumConst(_) => return SP::Lit(None),
            _ => return SP::Wild,
        };
        let tag = match r {
            Res::Variant(VariantRef::Adt(_, i)) | Res::Variant(VariantRef::Builtin(_, i)) => *i,
            _ => 0,
        };
        SP::Ctor(tag, self.seq(ps, &fields))
    }

    /// Is a row of wildcards useful against `rows` (i.e. are the rows non-exhaustive)?
    pub fn useful(&self, rows: Vec<Vec<SP>>, tys: &[Ty]) -> bool {
        if tys.is_empty() {
            return rows.is_empty();
        }
        // expand or-patterns in the first column
        let mut expanded = Vec::new();
        for r in rows {
            Self::expand(r, &mut expanded);
        }
        let rows = expanded;
        let t = &tys[0];
        let rest = &tys[1..];
        if let Some(all) = self.ctors(t) {
            let present: Vec<bool> =
                (0..all.len()).map(|c| rows.iter().any(|r| matches!(&r[0], SP::Ctor(k, _) if *k as usize == c))).collect();
            if present.iter().all(|x| *x) {
                for (c, fts) in all.iter().enumerate() {
                    let spec = Self::specialize(&rows, c as u32, fts.len());
                    let mut ntys = fts.clone();
                    ntys.extend_from_slice(rest);
                    if self.useful(spec, &ntys) {
                        return true;
                    }
                }
                return false;
            }
            return self.useful(Self::default_rows(&rows), rest);
        }
        // infinite domain: literal rows cover everything only if their intervals do
        if let Some((lo, hi)) = domain(t) {
            let mut iv: Vec<(i128, i128)> = rows.iter().filter_map(|r| if let SP::Lit(Some(x)) = r[0] { Some(x) } else { None }).collect();
            iv.sort();
            let mut next = lo;
            for (a, b) in iv {
                if a > next {
                    break;
                }
                if b >= next {
                    next = b + 1;
                }
            }
            if next > hi {
                let as_wild: Vec<Vec<SP>> = rows
                    .iter()
                    .map(|r| {
                        let mut r = r.clone();
                        if matches!(r[0], SP::Lit(Some(_))) {
                            r[0] = SP::Wild;
                        }
                        r
                    })
                    .collect();
                return self.useful(Self::default_rows(&as_wild), rest);
            }
        }
        self.useful(Self::default_rows(&rows), rest)
    }

    fn expand(r: Vec<SP>, out: &mut Vec<Vec<SP>>) {
        if let Some(SP::Or(alts)) = r.first() {
            for a in alts.clone() {
                let mut nr = r.clone();
                nr[0] = a;
                Self::expand(nr, out);
            }
        } else {
            out.push(r);
        }
    }

    fn specialize(rows: &[Vec<SP>], c: u32, arity: usize) -> Vec<Vec<SP>> {
        let mut out = Vec::new();
        for r in rows {
            match &r[0] {
                SP::Ctor(k, subs) if *k == c => {
                    let mut nr = subs.clone();
                    nr.resize(arity, SP::Wild);
                    nr.extend_from_slice(&r[1..]);
                    out.push(nr);
                }
                SP::Wild => {
                    let mut nr = vec![SP::Wild; arity];
                    nr.extend_from_slice(&r[1..]);
                    out.push(nr);
                }
                _ => {}
            }
        }
        out
    }

    fn default_rows(rows: &[Vec<SP>]) -> Vec<Vec<SP>> {
        rows.iter().filter(|r| matches!(r[0], SP::Wild)).map(|r| r[1..].to_vec()).collect()
    }
}

fn inst_args(t: &Ty) -> &[Ty] {
    match t {
        Ty::Inst(_, args) => args,
        _ => &[],
    }
}
