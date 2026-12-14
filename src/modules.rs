//! Modules: flatten the module tree, resolve `use` declarations and rewrite
//! paths through modules (`crate::`, `self::`, `super::`, child modules) to
//! absolute item keys (`crate::geo::Circle`) understood by the checker.
//!
//! Every item gets the absolute key `crate::<module path>::<name>`. A module
//! sees its own items and its imports by simple name; any item is reachable by
//! its absolute key once privacy was checked here.

use std::collections::HashMap;

use crate::ast::*;
use crate::diag::{Diag, Pos};

type MResult<T> = Result<T, Diag>;

#[derive(Clone, Debug)]
enum Target {
    Item(String),
    Module(String),
}

#[derive(Default, Clone, Debug)]
struct ModInfo {
    parent: Option<String>,
    /// declared items: name -> pub
    items: HashMap<String, bool>,
    /// child modules: name -> pub
    children: HashMap<String, bool>,
    /// resolved `use` entries: name -> (target, pub use)
    aliases: HashMap<String, (Target, bool)>,
}

/// The flattened program handed to the checker.
pub struct Flat {
    /// (module path, item); `""` is the crate root
    pub items: Vec<(String, Item)>,
    /// per module: simple name -> absolute key of an item it can name directly
    pub overlay: HashMap<String, Vec<(String, String)>>,
    pub modules: Vec<String>,
}

pub fn abs_key(m: &str, name: &str) -> String {
    if m.is_empty() {
        format!("crate::{}", name)
    } else {
        format!("crate::{}::{}", m, name)
    }
}

fn join(m: &str, name: &str) -> String {
    if m.is_empty() {
        name.to_string()
    } else {
        format!("{}::{}", m, name)
    }
}

fn item_name(it: &Item) -> Option<&str> {
    Some(match it {
        Item::Fn(f) => &f.name,
        Item::Struct(s) => &s.name,
        Item::Enum(e) => &e.name,
        Item::Const(c) => &c.name,
        Item::Trait(t) => &t.name,
        Item::TypeAlias(t) => &t.name,
        _ => return None,
    })
}

fn is_std(first: &str) -> bool {
    matches!(first, "std" | "core" | "alloc")
}

struct Resolver {
    mods: HashMap<String, ModInfo>,
    /// battery crates: root modules every module can name (Rust's extern prelude)
    externs: Vec<String>,
    /// per module: std imports (name -> full path), for std overlays (`process::Command`)
    std_alias: HashMap<String, HashMap<String, Vec<String>>>,
}

impl Resolver {
    fn collect(&mut self, m: &str, items: &[Item], vis: &[bool]) -> MResult<()> {
        for (k, it) in items.iter().enumerate() {
            let is_pub = vis.get(k).cloned().unwrap_or(false);
            match it {
                Item::Mod(md) => {
                    let info = self.mods.get_mut(m).unwrap();
                    if info.children.insert(md.name.clone(), is_pub).is_some() || info.items.contains_key(&md.name) {
                        return Err(Diag::new("H011", format!("the name `{}` is defined multiple times", md.name), md.pos));
                    }
                    let path = join(m, &md.name);
                    if md.ext {
                        self.externs.push(md.name.clone());
                    }
                    self.mods.insert(path.clone(), ModInfo { parent: Some(m.to_string()), ..Default::default() });
                    let inner = md.items.as_deref().unwrap_or(&[]);
                    self.collect(&path, inner, &md.vis)?;
                }
                _ => {
                    if let Some(n) = item_name(it) {
                        self.mods.get_mut(m).unwrap().items.insert(n.to_string(), is_pub);
                    }
                }
            }
        }
        Ok(())
    }

    /// Is something declared in module `owner` with visibility `is_pub` visible from `from`?
    fn visible(owner: &str, is_pub: bool, from: &str) -> bool {
        is_pub || owner.is_empty() || from == owner || from.starts_with(&format!("{}::", owner))
    }

    /// Resolve the module prefix of a path used in module `m`. Returns the number
    /// of segments consumed and the target (an item after the module chain, or a
    /// module when the whole path names one); `None` if the path does not start
    /// with a module.
    fn resolve(&self, m: &str, segs: &[&str], pos: Pos) -> MResult<Option<(usize, Target)>> {
        if segs.is_empty() {
            return Ok(None);
        }
        let mut i = 0;
        let mut cur: String;
        match segs[0] {
            "crate" => {
                cur = String::new();
                i = 1;
            }
            "self" => {
                cur = m.to_string();
                i = 1;
            }
            "super" => {
                cur = m.to_string();
                while i < segs.len() && segs[i] == "super" {
                    cur = match self.mods.get(&cur).and_then(|x| x.parent.clone()) {
                        Some(p) => p,
                        None => return Err(Diag::new("H002", "there are too many leading `super` keywords", pos)),
                    };
                    i += 1;
                }
            }
            first => {
                let info = &self.mods[m];
                if info.children.contains_key(first) {
                    cur = join(m, first);
                    i = 1;
                } else if let Some((Target::Module(p), _)) = info.aliases.get(first) {
                    cur = p.clone();
                    i = 1;
                } else if self.externs.iter().any(|x| x == first) {
                    cur = first.to_string();
                    i = 1;
                } else {
                    return Ok(None);
                }
            }
        }
        while i < segs.len() {
            let name = segs[i];
            let info = &self.mods[&cur];
            if let Some(&p) = info.children.get(name) {
                if !Self::visible(&cur, p, m) {
                    return Err(Diag::new("H015", format!("module `{}` is private", name), pos));
                }
                cur = join(&cur, name);
                i += 1;
                continue;
            }
            if let Some(&p) = info.items.get(name) {
                if !Self::visible(&cur, p, m) {
                    return Err(Diag::new("H015", format!("`{}` is private", name), pos));
                }
                return Ok(Some((i + 1, Target::Item(abs_key(&cur, name)))));
            }
            if let Some((t, p)) = info.aliases.get(name) {
                if !Self::visible(&cur, *p, m) {
                    return Err(Diag::new("H015", format!("`{}` is private", name), pos));
                }
                match t {
                    Target::Item(k) => return Ok(Some((i + 1, Target::Item(k.clone())))),
                    Target::Module(p) => {
                        cur = p.clone();
                        i += 1;
                        continue;
                    }
                }
            }
            // a std overlay battery is named as the std module it serves
            let shown = crate::batteries::STD_OVERLAYS
                .iter()
                .find(|o| o.1 == cur)
                .map(|o| format!("std::{}", o.0))
                .unwrap_or_else(|| cur.to_string());
            let where_ = if cur.is_empty() { "the crate root".to_string() } else { format!("module `{}`", shown) };
            return Err(Diag::new("H002", format!("cannot find `{}` in {}", name, where_), pos));
        }
        Ok(Some((i, Target::Module(cur))))
    }

    /// Resolve the `use` declarations of every module (a few rounds for re-exports).
    fn resolve_uses(&mut self, flat_uses: &[(String, UseDecl)]) -> MResult<()> {
        for round in 0..4 {
            let last = round == 3;
            for (m, u) in flat_uses {
                for (path, alias, pos) in &u.entries {
                    let over = crate::batteries::std_overlay(path);
                    let path = over.as_ref().unwrap_or(path);
                    let segs: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
                    if segs.is_empty() || is_std(segs[0]) {
                        continue;
                    }
                    let r = match self.resolve(m, &segs, *pos) {
                        Ok(r) => r,
                        Err(e) if last => return Err(e),
                        Err(_) => continue,
                    };
                    match (r, alias) {
                        (Some((n, Target::Item(k))), Some(a)) if n == segs.len() => {
                            self.mods.get_mut(m).unwrap().aliases.insert(a.clone(), (Target::Item(k), u.is_pub));
                        }
                        (Some((n, Target::Module(p))), Some(a)) if n == segs.len() => {
                            self.mods.get_mut(m).unwrap().aliases.insert(a.clone(), (Target::Module(p), u.is_pub));
                        }
                        (Some((_, Target::Module(p))), None) => {
                            // glob import of a module's visible items and child modules
                            let src = self.mods[&p].clone();
                            let dst = self.mods.get_mut(m).unwrap();
                            for (name, vis) in &src.items {
                                if Self::visible(&p, *vis, m) {
                                    dst.aliases.entry(name.clone()).or_insert((Target::Item(abs_key(&p, name)), u.is_pub));
                                }
                            }
                            for (name, vis) in &src.children {
                                if Self::visible(&p, *vis, m) {
                                    dst.aliases.entry(name.clone()).or_insert((Target::Module(join(&p, name)), u.is_pub));
                                }
                            }
                            for (name, (t, vis)) in &src.aliases {
                                if *vis {
                                    dst.aliases.entry(name.clone()).or_insert((t.clone(), u.is_pub));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// `std::process::Command` (or `process::Command` after `use std::process;`)
    /// -> `std_process::Command`: parts of std served by a battery.
    fn overlay_std(&self, m: &str, p: &mut Path) {
        if p.segs.len() < 2 {
            return;
        }
        let mut names: Vec<String> = p.segs.iter().map(|s| s.name.clone()).collect();
        let mut head = 1;
        if !is_std(&names[0]) {
            match self.std_alias.get(m).and_then(|a| a.get(&names[0])) {
                Some(full) => {
                    let mut v = full.clone();
                    v.extend(names[1..].iter().cloned());
                    head = full.len();
                    names = v;
                }
                None => return,
            }
        }
        if let Some(np) = crate::batteries::std_overlay(&names) {
            // np = [battery, rest of names after `std::module`]
            let skip = 2 - (head - 1).min(2);
            let first = PathSeg { name: np[0].clone(), generics: vec![], assoc: vec![], lifetimes: vec![], pos: p.segs[0].pos };
            let mut segs = vec![first];
            segs.extend(p.segs[skip..].iter().cloned());
            p.segs = segs;
        }
    }

    /// Rewrite a path used in module `m`: a module prefix plus the item it names
    /// become one segment holding the item's absolute key.
    fn rewrite(&self, m: &str, p: &mut Path) -> MResult<()> {
        self.overlay_std(m, p);
        let segs: Vec<String> = p.segs.iter().map(|s| s.name.clone()).collect();
        let refs: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
        if refs.len() < 2 {
            return Ok(());
        }
        if is_std(refs[0]) {
            return Ok(());
        }
        match self.resolve(m, &refs, p.pos)? {
            Some((n, Target::Item(k))) => {
                let mut seg = p.segs[n - 1].clone();
                seg.name = k;
                seg.pos = p.segs[0].pos;
                let mut out = vec![seg];
                out.extend(p.segs[n..].iter().cloned());
                p.segs = out;
            }
            Some((_, Target::Module(_))) => {
                return Err(Diag::new("H002", format!("expected a type or value, found module `{}`", segs.join("::")), p.pos))
            }
            None => {}
        }
        Ok(())
    }
}

/// A type alias: generic parameter names and the aliased path, made
/// absolute (resolvable from any module).
struct Alias {
    generics: Vec<String>,
    body: Path,
}

/// Replace the type parameters `ps` by `args` in a type.
fn subst_ty(t: &mut TypeExpr, ps: &[String], args: &[TypeExpr]) {
    if let TypeExpr::Path(p) = t {
        if p.segs.len() == 1 && p.segs[0].generics.is_empty() {
            if let Some(i) = ps.iter().position(|x| *x == p.segs[0].name) {
                *t = args[i].clone();
                return;
            }
        }
    }
    match t {
        TypeExpr::Path(p) => subst_path(p, ps, args),
        TypeExpr::Ref(_, i, _, _) | TypeExpr::Slice(i, _) | TypeExpr::Array(i, _, _) => subst_ty(i, ps, args),
        TypeExpr::Tuple(ts, _) | TypeExpr::Dyn(ts, _) | TypeExpr::Impl(ts, _) => ts.iter_mut().for_each(|x| subst_ty(x, ps, args)),
        TypeExpr::Fn(xs, r, _) => {
            xs.iter_mut().for_each(|x| subst_ty(x, ps, args));
            if let Some(r) = r {
                subst_ty(r, ps, args);
            }
        }
        TypeExpr::Never(_) | TypeExpr::Infer(_) => {}
    }
}

fn subst_path(p: &mut Path, ps: &[String], args: &[TypeExpr]) {
    for s in p.segs.iter_mut() {
        s.generics.iter_mut().for_each(|g| subst_ty(g, ps, args));
        s.assoc.iter_mut().for_each(|(_, g)| subst_ty(g, ps, args));
    }
}

/// Does the type mention one of the names `ps`?
fn mentions(t: &TypeExpr, ps: &[String]) -> bool {
    match t {
        TypeExpr::Path(p) => p.segs.iter().any(|s| {
            (p.segs.len() == 1 && ps.contains(&s.name))
                || s.generics.iter().any(|g| mentions(g, ps))
                || s.assoc.iter().any(|(_, g)| mentions(g, ps))
        }),
        TypeExpr::Ref(_, i, _, _) | TypeExpr::Slice(i, _) | TypeExpr::Array(i, _, _) => mentions(i, ps),
        TypeExpr::Tuple(ts, _) | TypeExpr::Dyn(ts, _) | TypeExpr::Impl(ts, _) => ts.iter().any(|x| mentions(x, ps)),
        TypeExpr::Fn(xs, r, _) => xs.iter().any(|x| mentions(x, ps)) || r.as_ref().is_some_and(|r| mentions(r, ps)),
        TypeExpr::Never(_) | TypeExpr::Infer(_) => false,
    }
}

impl Resolver {
    /// Absolute key of the item a one-segment name means in module `m`.
    fn item_key(&self, m: &str, name: &str) -> Option<String> {
        let info = self.mods.get(m)?;
        if info.items.contains_key(name) {
            return Some(abs_key(m, name));
        }
        match info.aliases.get(name) {
            Some((Target::Item(k), _)) => Some(k.clone()),
            _ => None,
        }
    }

    /// Make a path written in module `m` resolvable from any module: module
    /// paths and local items become absolute keys, std imports full std paths.
    fn absolutize(&self, m: &str, p: &mut Path, std_uses: &HashMap<String, HashMap<String, Vec<String>>>) -> MResult<()> {
        if p.segs.len() >= 2 {
            self.rewrite(m, p)?;
        }
        if p.segs.len() == 1 && !p.segs[0].name.starts_with("crate::") {
            let name = p.segs[0].name.clone();
            if let Some(k) = self.item_key(m, &name) {
                p.segs[0].name = k;
            } else if let Some(full) = std_uses.get(m).and_then(|u| u.get(&name)) {
                let last = p.segs[0].clone();
                let mut segs: Vec<PathSeg> = full[..full.len() - 1]
                    .iter()
                    .map(|n| PathSeg { name: n.clone(), generics: vec![], assoc: vec![], lifetimes: vec![], pos: last.pos })
                    .collect();
                segs.push(PathSeg { name: full[full.len() - 1].clone(), ..last });
                p.segs = segs;
            }
        }
        for s in p.segs.iter_mut() {
            for g in s.generics.iter_mut().chain(s.assoc.iter_mut().map(|(_, g)| g)) {
                let mut err = None;
                walk_ty(g, &mut |q: &mut Path| {
                    if err.is_none() {
                        if let Err(e) = self.absolutize(m, q, std_uses) {
                            err = Some(e);
                        }
                    }
                });
                if let Some(e) = err {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

/// Expand a path whose head names a type alias (`Map<String, Value>`,
/// `Map::new`): the aliased path with the arguments substituted (without
/// arguments, the parameters are left to inference).
fn expand_alias(p: &mut Path, m: &str, r: &Resolver, aliases: &HashMap<String, Alias>) -> MResult<()> {
    for _ in 0..16 {
        let head = &p.segs[0].name;
        let key = if head.starts_with("crate::") {
            head.clone()
        } else {
            match r.item_key(m, head) {
                Some(k) => k,
                None => return Ok(()),
            }
        };
        let a = match aliases.get(&key) {
            Some(a) => a,
            None => return Ok(()),
        };
        let args = p.segs[0].generics.clone();
        let mut body = a.body.clone();
        if !args.is_empty() {
            if args.len() != a.generics.len() {
                return Err(Diag::new(
                    "H004",
                    format!("type alias takes {} generic arguments but {} were supplied", a.generics.len(), args.len()),
                    p.pos,
                ));
            }
            subst_path(&mut body, &a.generics, &args);
        } else if !a.generics.is_empty() {
            for s in body.segs.iter_mut() {
                if s.generics.iter().any(|g| mentions(g, &a.generics)) {
                    s.generics.clear();
                }
            }
        }
        let pos = p.segs[0].pos;
        for s in body.segs.iter_mut() {
            s.pos = pos;
        }
        body.segs.extend(p.segs[1..].iter().cloned());
        p.segs = body.segs;
    }
    Err(Diag::new("H002", "type alias expands too deeply (a cycle?)", p.pos))
}

/// Flatten modules, resolve imports and rewrite module paths.
pub fn flatten(prog: &Program) -> MResult<Flat> {
    let mut r = Resolver { mods: HashMap::new(), externs: vec![], std_alias: HashMap::new() };
    r.mods.insert(String::new(), ModInfo::default());
    let root_vis = vec![true; prog.items.len()];
    r.collect("", &prog.items, &root_vis)?;
    let mut flat_items = Vec::new();
    gather("", &prog.items, &mut flat_items);
    let uses: Vec<(String, UseDecl)> = flat_items
        .iter()
        .filter_map(|(m, it)| match it {
            Item::Use(u) => Some((m.clone(), u.clone())),
            _ => None,
        })
        .collect();
    r.resolve_uses(&uses)?;
    // std imports per module (name -> full path), for alias bodies
    let mut std_uses: HashMap<String, HashMap<String, Vec<String>>> = HashMap::new();
    for (m, u) in &uses {
        for (path, alias, _) in &u.entries {
            if let (Some(a), Some(first)) = (alias, path.first()) {
                if is_std(first) {
                    std_uses.entry(m.clone()).or_default().insert(a.clone(), path.clone());
                }
            }
        }
    }
    r.std_alias = std_uses.clone();
    // type aliases, their bodies resolvable from any module
    let mut aliases: HashMap<String, Alias> = HashMap::new();
    for (m, it) in &flat_items {
        if let Item::TypeAlias(t) = it {
            let mut body = match &t.ty {
                TypeExpr::Path(p) => p.clone(),
                other => return Err(Diag::new("H010", "a type alias of a non-path type is not supported", other.pos())),
            };
            // the alias's own parameters stay as they are
            let saved: Vec<String> = t.generics.clone();
            if !(body.segs.len() == 1 && saved.contains(&body.segs[0].name)) {
                r.absolutize(m, &mut body, &std_uses)?;
            }
            aliases.insert(abs_key(m, &t.name), Alias { generics: t.generics.clone(), body });
        }
    }
    // rewrite paths
    let mut out = Vec::new();
    for (m, mut it) in flat_items {
        if let Item::TypeAlias(_) = it {
            continue;
        }
        if let Item::Use(u) = &mut it {
            // keep std imports and enum-variant imports for the checker
            let mut keep = Vec::new();
            for (path, alias, pos) in &u.entries {
                let over = crate::batteries::std_overlay(path);
                let path = over.as_ref().unwrap_or(path);
                let segs: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
                if is_std(segs[0]) {
                    keep.push((path.clone(), alias.clone(), *pos));
                    continue;
                }
                match r.resolve(&m, &segs, *pos)? {
                    // a type alias is expanded where it is used
                    Some((_, Target::Item(k))) if aliases.contains_key(&k) => {}
                    Some((n, Target::Item(k))) if n < segs.len() || alias.is_none() => {
                        let mut np = vec![k];
                        np.extend(path[n..].iter().cloned());
                        keep.push((np, alias.clone(), *pos));
                    }
                    Some(_) => {}
                    None => keep.push((path.clone(), alias.clone(), *pos)),
                }
            }
            u.entries = keep;
        } else {
            let mut err = None;
            walk_item(&mut it, &mut |p: &mut Path| {
                if err.is_none() {
                    if let Err(e) =
                        r.rewrite(&m, p).and_then(|_| if aliases.is_empty() { Ok(()) } else { expand_alias(p, &m, &r, &aliases) })
                    {
                        err = Some(e);
                    }
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
        }
        out.push((m, it));
    }
    let mut overlay: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (m, info) in &r.mods {
        let v = overlay.entry(m.clone()).or_default();
        for name in info.items.keys() {
            v.push((name.clone(), abs_key(m, name)));
        }
        for (name, (t, _)) in &info.aliases {
            if let Target::Item(k) = t {
                v.push((name.clone(), k.clone()));
            }
        }
    }
    let mut modules: Vec<String> = r.mods.keys().cloned().collect();
    modules.sort();
    Ok(Flat { items: out, overlay, modules })
}

fn gather(m: &str, items: &[Item], out: &mut Vec<(String, Item)>) {
    for it in items {
        match it {
            Item::Mod(md) => {
                let path = join(m, &md.name);
                gather(&path, md.items.as_deref().unwrap_or(&[]), out);
            }
            _ => out.push((m.to_string(), it.clone())),
        }
    }
}

// ------------------------------------------------------------ path visitor

fn walk_item(it: &mut Item, f: &mut dyn FnMut(&mut Path)) {
    match it {
        Item::Fn(fd) => walk_fn(fd, f),
        Item::Struct(s) => {
            walk_generics(&mut s.generics, f);
            walk_fields(&mut s.fields, f);
        }
        Item::Enum(e) => {
            walk_generics(&mut e.generics, f);
            for v in e.variants.iter_mut() {
                walk_fields(&mut v.fields, f);
                if let Some(d) = &mut v.disc {
                    walk_expr(d, f);
                }
            }
        }
        Item::Impl(im) => {
            walk_generics(&mut im.generics, f);
            walk_ty(&mut im.ty, f);
            if let Some(t) = &mut im.trait_ {
                f(t);
                walk_path_args(t, f);
            }
            for fd in im.fns.iter_mut() {
                walk_fn(fd, f);
            }
            for c in im.consts.iter_mut() {
                walk_ty(&mut c.ty, f);
                walk_expr(&mut c.value, f);
            }
            for (_, t, _) in im.assoc_types.iter_mut() {
                walk_ty(t, f);
            }
        }
        Item::Const(c) => {
            walk_ty(&mut c.ty, f);
            walk_expr(&mut c.value, f);
        }
        Item::Trait(t) => {
            walk_generics(&mut t.generics, f);
            for b in t.supertraits.iter_mut() {
                walk_ty(b, f);
            }
            for (fd, _) in t.methods.iter_mut() {
                walk_fn(fd, f);
            }
        }
        Item::Use(_) | Item::Mod(_) | Item::TypeAlias(_) => {}
    }
}

fn walk_generics(gs: &mut [GenericParam], f: &mut dyn FnMut(&mut Path)) {
    for g in gs.iter_mut() {
        for b in g.bounds.iter_mut() {
            walk_ty(b, f);
        }
    }
}

fn walk_fields(fs: &mut Fields, f: &mut dyn FnMut(&mut Path)) {
    match fs {
        Fields::Named(v) => v.iter_mut().for_each(|x| walk_ty(&mut x.1, f)),
        Fields::Tuple(v) => v.iter_mut().for_each(|x| walk_ty(x, f)),
        Fields::Unit => {}
    }
}

fn walk_fn(fd: &mut FnDecl, f: &mut dyn FnMut(&mut Path)) {
    walk_generics(&mut fd.generics, f);
    for p in fd.params.iter_mut() {
        walk_pat(&mut p.pat, f);
        walk_ty(&mut p.ty, f);
    }
    if let Some(r) = &mut fd.ret {
        walk_ty(r, f);
    }
    walk_block(&mut fd.body, f);
}

fn walk_path_args(p: &mut Path, f: &mut dyn FnMut(&mut Path)) {
    for s in p.segs.iter_mut() {
        for g in s.generics.iter_mut() {
            walk_ty(g, f);
        }
        for (_, t) in s.assoc.iter_mut() {
            walk_ty(t, f);
        }
    }
}

fn walk_ty(t: &mut TypeExpr, f: &mut dyn FnMut(&mut Path)) {
    match t {
        TypeExpr::Path(p) => {
            f(p);
            walk_path_args(p, f);
        }
        TypeExpr::Ref(_, i, _, _) | TypeExpr::Slice(i, _) => walk_ty(i, f),
        TypeExpr::Array(i, n, _) => {
            walk_ty(i, f);
            walk_expr(n, f);
        }
        TypeExpr::Tuple(ts, _) | TypeExpr::Dyn(ts, _) | TypeExpr::Impl(ts, _) => ts.iter_mut().for_each(|x| walk_ty(x, f)),
        TypeExpr::Fn(ps, r, _) => {
            ps.iter_mut().for_each(|x| walk_ty(x, f));
            if let Some(r) = r {
                walk_ty(r, f);
            }
        }
        TypeExpr::Never(_) | TypeExpr::Infer(_) => {}
    }
}

fn walk_block(b: &mut Block, f: &mut dyn FnMut(&mut Path)) {
    for s in b.stmts.iter_mut() {
        match s {
            Stmt::Let { pat, ty, init, els, .. } => {
                walk_pat(pat, f);
                if let Some(t) = ty {
                    walk_ty(t, f);
                }
                if let Some(e) = init {
                    walk_expr(e, f);
                }
                if let Some(b) = els {
                    walk_block(b, f);
                }
            }
            Stmt::Expr(e, _) => walk_expr(e, f),
            Stmt::Empty => {}
        }
    }
    if let Some(t) = &mut b.tail {
        walk_expr(t, f);
    }
}

fn walk_fmt(fa: &mut Option<FormatArgs>, f: &mut dyn FnMut(&mut Path)) {
    if let Some(fa) = fa {
        fa.args.iter_mut().for_each(|x| walk_expr(x, f));
    }
}

fn walk_expr(e: &mut Expr, f: &mut dyn FnMut(&mut Path)) {
    match &mut e.kind {
        ExprKind::Lit(_) | ExprKind::Continue(_) => {}
        ExprKind::Path(p) => {
            f(p);
            walk_path_args(p, f);
        }
        ExprKind::Unary(_, x) | ExprKind::Ref(_, x) | ExprKind::Field(x, _) | ExprKind::TupleField(x, _) | ExprKind::Try(x) => {
            walk_expr(x, f)
        }
        ExprKind::Binary(_, a, b) | ExprKind::Assign(a, b) | ExprKind::AssignOp(_, a, b) | ExprKind::Index(a, b, _) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Call(c, args) => {
            walk_expr(c, f);
            args.iter_mut().for_each(|x| walk_expr(x, f));
        }
        ExprKind::MethodCall { recv, generics, args, .. } => {
            walk_expr(recv, f);
            generics.iter_mut().for_each(|x| walk_ty(x, f));
            args.iter_mut().for_each(|x| walk_expr(x, f));
        }
        ExprKind::Struct { path, fields, base } => {
            f(path);
            walk_path_args(path, f);
            fields.iter_mut().for_each(|x| walk_expr(&mut x.1, f));
            if let Some(b) = base {
                walk_expr(b, f);
            }
        }
        ExprKind::Tuple(es) | ExprKind::Array(es) => es.iter_mut().for_each(|x| walk_expr(x, f)),
        ExprKind::ArrayRepeat(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Block(b) | ExprKind::Loop(b, _) => walk_block(b, f),
        ExprKind::If(c, t, els) => {
            walk_expr(c, f);
            walk_block(t, f);
            if let Some(x) = els {
                walk_expr(x, f);
            }
        }
        ExprKind::Let(p, x) => {
            walk_pat(p, f);
            walk_expr(x, f);
        }
        ExprKind::Match(x, arms) => {
            walk_expr(x, f);
            for a in arms.iter_mut() {
                walk_pat(&mut a.pat, f);
                if let Some(g) = &mut a.guard {
                    walk_expr(g, f);
                }
                walk_expr(&mut a.body, f);
            }
        }
        ExprKind::While(c, b, _) => {
            walk_expr(c, f);
            walk_block(b, f);
        }
        ExprKind::For(p, it, b, _) => {
            walk_pat(p, f);
            walk_expr(it, f);
            walk_block(b, f);
        }
        ExprKind::Break(_, v) | ExprKind::Return(v) => {
            if let Some(v) = v {
                walk_expr(v, f);
            }
        }
        ExprKind::Closure { params, ret, body, .. } => {
            for p in params.iter_mut() {
                walk_pat(&mut p.pat, f);
                if let Some(t) = &mut p.ty {
                    walk_ty(t, f);
                }
            }
            if let Some(r) = ret {
                walk_ty(r, f);
            }
            walk_expr(body, f);
        }
        ExprKind::Cast(x, t) => {
            walk_expr(x, f);
            walk_ty(t, f);
        }
        ExprKind::Range(a, b, _) => {
            if let Some(a) = a {
                walk_expr(a, f);
            }
            if let Some(b) = b {
                walk_expr(b, f);
            }
        }
        ExprKind::Macro(m) => match m {
            MacroCall::Fmt { fmt, .. } => walk_fmt(fmt, f),
            MacroCall::Write { target, fmt, .. } => {
                walk_expr(target, f);
                walk_fmt(fmt, f);
            }
            MacroCall::Vec(es) => es.iter_mut().for_each(|x| walk_expr(x, f)),
            MacroCall::VecRepeat(a, b) => {
                walk_expr(a, f);
                walk_expr(b, f);
            }
            MacroCall::Assert { cond, fmt, .. } => {
                walk_expr(cond, f);
                walk_fmt(fmt, f);
            }
            MacroCall::AssertCmp { left, right, fmt, .. } => {
                walk_expr(left, f);
                walk_expr(right, f);
                walk_fmt(fmt, f);
            }
            MacroCall::Matches(x, p, g) => {
                walk_expr(x, f);
                walk_pat(p, f);
                if let Some(g) = g {
                    walk_expr(g, f);
                }
            }
        },
    }
}

fn walk_pat(p: &mut Pat, f: &mut dyn FnMut(&mut Path)) {
    match &mut p.kind {
        PatKind::Wild | PatKind::Rest => {}
        PatKind::Ident { sub, .. } => {
            if let Some(s) = sub {
                walk_pat(s, f);
            }
        }
        PatKind::Lit(e) => walk_expr(e, f),
        PatKind::Range(a, b, _) => {
            if let Some(a) = a {
                walk_expr(a, f);
            }
            if let Some(b) = b {
                walk_expr(b, f);
            }
        }
        PatKind::Tuple(ps) | PatKind::Or(ps) | PatKind::Slice(ps) => ps.iter_mut().for_each(|x| walk_pat(x, f)),
        PatKind::Path(path) => f(path),
        PatKind::TupleStruct(path, ps) => {
            f(path);
            ps.iter_mut().for_each(|x| walk_pat(x, f));
        }
        PatKind::Struct(path, fs, _) => {
            f(path);
            fs.iter_mut().for_each(|x| walk_pat(&mut x.1, f));
        }
        PatKind::Ref(x, _) => walk_pat(x, f),
    }
}
