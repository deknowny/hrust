//! `std::path` (`Path`, `PathBuf`), `std::ffi` (`OsStr`, `OsString`) and the
//! file handles of `std::fs` (`File`, `BufReader<File>`, `read_dir`,
//! `Metadata`). Paths and OS strings are strings in the VM (a program's paths
//! are UTF-8: it can only write them as string literals or get them from
//! here); the operations on them are std's own, on the host's `Path`, so the
//! results are the platform's, as in the program compiled by rustc. Every call
//! that reaches the file system checks its path (`--allow-read`,
//! `--allow-write`) as the `std::fs` functions do.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use super::{charge_mem, checked_path, int, io_err, io_res, n, seq, str_mut, sv, vec_mut, vv};
use crate::perms::Access;
use crate::value::{Value, SLOT};
use crate::vm::{type_err, Args, NativeFn, VResult, Vm};

/// An open file of the program (`File`; a `BufReader<File>` wraps it in place).
pub enum OpenFile {
    Plain(File),
    Buffered(BufReader<File>),
}

impl OpenFile {
    fn file(&self) -> &File {
        match self {
            OpenFile::Plain(f) => f,
            OpenFile::Buffered(b) => b.get_ref(),
        }
    }
    fn reader(&mut self) -> &mut dyn Read {
        match self {
            OpenFile::Plain(f) => f,
            OpenFile::Buffered(b) => b,
        }
    }
    fn writer(&mut self) -> &mut File {
        match self {
            OpenFile::Plain(f) => f,
            OpenFile::Buffered(b) => b.get_mut(),
        }
    }
}

fn s(v: &Value) -> VResult<String> {
    Ok(sv(v)?.s.clone())
}

fn pv(p: &Path) -> Value {
    Value::str(p.to_string_lossy().into_owned())
}

fn opt_os(o: Option<&std::ffi::OsStr>) -> Value {
    match o {
        Some(x) => Value::some(Value::str(x.to_string_lossy().into_owned())),
        None => Value::none(),
    }
}

fn not_open() -> std::io::Error {
    std::io::Error::other("hrust: file is closed")
}

fn handle(vm: &Vm, a: Args) -> VResult<u64> {
    Ok(int(&vm.arg(a, 0)?)? as u64)
}

/// Run `f` on the open file behind argument 0.
fn with_file<R>(vm: &mut Vm, a: Args, f: impl FnOnce(&mut OpenFile) -> std::io::Result<R>) -> VResult<std::io::Result<R>> {
    let id = handle(vm, a)?;
    Ok(match vm.files.get_mut(&id) {
        Some(file) => f(file),
        None => Err(not_open()),
    })
}

fn add_file(vm: &mut Vm, f: OpenFile) -> Value {
    let id = vm.next_file;
    vm.next_file += 1;
    vm.files.insert(id, f);
    Value::Int(id as i64)
}

/// `(is_dir, is_file, is_symlink, len)`
fn meta_value(m: &std::fs::Metadata) -> Value {
    let t = m.file_type();
    Value::tuple(vec![Value::Bool(t.is_dir()), Value::Bool(t.is_file()), Value::Bool(t.is_symlink()), Value::Int(m.len() as i64)])
}

fn meta_field(vm: &Vm, a: Args, i: usize) -> VResult<Value> {
    let v = vm.arg(a, 0)?;
    v.fields().and_then(|f| f.get(i).cloned()).ok_or_else(|| type_err("Metadata", &v))
}

/// A path the program reads: the checked path, or None outside `--allow-read`.
fn readable(vm: &Vm, a: Args) -> VResult<Option<PathBuf>> {
    let p = s(&vm.arg(a, 0)?)?;
    Ok(checked_path(vm, &p, Access::Read).ok())
}

/// The bytes of a `&[u8]` / `&str` argument.
fn bytes_arg(vm: &Vm, a: Args, i: usize) -> VResult<Vec<u8>> {
    match vm.arg(a, i)? {
        Value::Str(h) => Ok(h.s.as_bytes().to_vec()),
        v @ Value::Vec(_) => vv(&v)?.v.iter().map(|x| int(x).map(|b| b as u8)).collect(),
        v => Err(type_err("bytes", &v)),
    }
}

fn denied(m: String) -> Value {
    Value::err(io_err(&std::io::Error::new(std::io::ErrorKind::PermissionDenied, m)))
}

/// `fs::read_dir` / `Path::read_dir`: the entries at once (`(path, path for the OS)`).
fn read_dir(vm: &mut Vm, a: Args) -> VResult<Value> {
    let orig = s(&vm.arg(a, 0)?)?;
    let real = match checked_path(vm, &orig, Access::Read) {
        Ok(p) => p,
        Err(m) => return Ok(denied(m)),
    };
    let rd = match std::fs::read_dir(&real) {
        Ok(rd) => rd,
        Err(e) => return Ok(Value::err(io_err(&e))),
    };
    let mut items = Vec::new();
    for e in rd {
        vm.charge(50)?;
        items.push(match e {
            Ok(e) => {
                let shown = Path::new(&orig).join(e.file_name());
                charge_mem((shown.as_os_str().len() * 2 + 4 * SLOT) as u64)?;
                Value::ok(Value::tuple(vec![pv(&shown), pv(&e.path())]))
            }
            Err(e) => Value::err(io_err(&e)),
        });
    }
    Ok(Value::ok(seq(items)))
}

fn metadata(vm: &mut Vm, a: Args, follow: bool) -> VResult<Value> {
    let orig = s(&vm.arg(a, 0)?)?;
    let real = match checked_path(vm, &orig, Access::Read) {
        Ok(p) => p,
        Err(m) => return Ok(denied(m)),
    };
    let m = if follow { std::fs::metadata(&real) } else { std::fs::symlink_metadata(&real) };
    Ok(io_res(m.map(|m| meta_value(&m))))
}

/// Replace the string behind `&mut self` with `f` applied to it as a `PathBuf`.
fn pathbuf_mut<R>(vm: &mut Vm, a: Args, f: impl FnOnce(&mut PathBuf) -> R) -> VResult<R> {
    let r = vm.raw(a, 0);
    str_mut(vm, &r, |s| {
        let mut p = PathBuf::from(std::mem::take(s));
        let out = f(&mut p);
        *s = p.to_string_lossy().into_owned();
        Ok(out)
    })
}

pub(super) fn native(key: &str) -> Option<NativeFn> {
    match key {
        "Path::new"
        | "OsStr::new"
        | "path.display"
        | "path.to_string_lossy"
        | "path.to_path_buf"
        | "path.as_os_str"
        | "pathbuf.as_path"
        | "pathbuf.into_os_string"
        | "osstr.to_string_lossy"
        | "osstr.to_os_string"
        | "osstring.as_os_str"
        | "cow.into_owned" => n(|vm, a, _| vm.arg(a, 0)),
        "PathBuf::new" | "OsString::new" => n(|_, _, _| Ok(Value::str(String::new()))),
        "path.to_str" | "osstr.to_str" => n(|vm, a, _| Ok(Value::some(vm.arg(a, 0)?))),
        "osstring.into_string" => n(|vm, a, _| Ok(Value::ok(vm.arg(a, 0)?))),
        "osstr.len" => n(|vm, a, _| Ok(Value::Int(sv(&vm.arg(a, 0)?)?.s.len() as i64))),
        "osstr.is_empty" => n(|vm, a, _| Ok(Value::Bool(sv(&vm.arg(a, 0)?)?.s.is_empty()))),
        "path.join" => n(|vm, a, _| {
            let (p, q) = (s(&vm.arg(a, 0)?)?, s(&vm.arg(a, 1)?)?);
            charge_mem((p.len() + q.len() + 1) as u64)?;
            Ok(pv(&Path::new(&p).join(&q)))
        }),
        "path.is_absolute" => n(|vm, a, _| Ok(Value::Bool(Path::new(&s(&vm.arg(a, 0)?)?).is_absolute()))),
        "path.is_relative" => n(|vm, a, _| Ok(Value::Bool(Path::new(&s(&vm.arg(a, 0)?)?).is_relative()))),
        "path.has_root" => n(|vm, a, _| Ok(Value::Bool(Path::new(&s(&vm.arg(a, 0)?)?).has_root()))),
        "path.file_name" => n(|vm, a, _| Ok(opt_os(Path::new(&s(&vm.arg(a, 0)?)?).file_name()))),
        "path.extension" => n(|vm, a, _| Ok(opt_os(Path::new(&s(&vm.arg(a, 0)?)?).extension()))),
        "path.file_stem" => n(|vm, a, _| Ok(opt_os(Path::new(&s(&vm.arg(a, 0)?)?).file_stem()))),
        "path.parent" => n(|vm, a, _| {
            let p = s(&vm.arg(a, 0)?)?;
            Ok(match Path::new(&p).parent() {
                Some(q) => Value::some(pv(q)),
                None => Value::none(),
            })
        }),
        "path.starts_with" => n(|vm, a, _| Ok(Value::Bool(Path::new(&s(&vm.arg(a, 0)?)?).starts_with(s(&vm.arg(a, 1)?)?)))),
        "path.ends_with" => n(|vm, a, _| Ok(Value::Bool(Path::new(&s(&vm.arg(a, 0)?)?).ends_with(s(&vm.arg(a, 1)?)?)))),
        "path.strip_prefix" => n(|vm, a, _| {
            let (p, q) = (s(&vm.arg(a, 0)?)?, s(&vm.arg(a, 1)?)?);
            Ok(match Path::new(&p).strip_prefix(&q) {
                Ok(r) => Value::ok(pv(r)),
                Err(_) => Value::err(Value::Unit),
            })
        }),
        "path.with_extension" => n(|vm, a, _| Ok(pv(&Path::new(&s(&vm.arg(a, 0)?)?).with_extension(s(&vm.arg(a, 1)?)?)))),
        "path.with_file_name" => n(|vm, a, _| Ok(pv(&Path::new(&s(&vm.arg(a, 0)?)?).with_file_name(s(&vm.arg(a, 1)?)?)))),
        "pathbuf.push" => n(|vm, a, _| {
            let q = s(&vm.arg(a, 1)?)?;
            charge_mem(q.len() as u64 + 1)?;
            pathbuf_mut(vm, a, |p| p.push(&q))?;
            Ok(Value::Unit)
        }),
        "pathbuf.pop" => n(|vm, a, _| Ok(Value::Bool(pathbuf_mut(vm, a, |p| p.pop())?))),
        "pathbuf.set_extension" => n(|vm, a, _| {
            let e = s(&vm.arg(a, 1)?)?;
            Ok(Value::Bool(pathbuf_mut(vm, a, |p| p.set_extension(&e))?))
        }),
        "pathbuf.set_file_name" => n(|vm, a, _| {
            let f = s(&vm.arg(a, 1)?)?;
            pathbuf_mut(vm, a, |p| p.set_file_name(&f))?;
            Ok(Value::Unit)
        }),
        "osstring.push" => n(|vm, a, _| {
            let q = s(&vm.arg(a, 1)?)?;
            charge_mem(q.len() as u64)?;
            let r = vm.raw(a, 0);
            str_mut(vm, &r, |x| {
                x.push_str(&q);
                Ok(())
            })?;
            Ok(Value::Unit)
        }),
        // the file system: outside `--allow-read` these see nothing (as std on an error)
        "path.exists" => n(|vm, a, _| Ok(Value::Bool(readable(vm, a)?.is_some_and(|p| p.exists())))),
        "path.is_file" => n(|vm, a, _| Ok(Value::Bool(readable(vm, a)?.is_some_and(|p| p.is_file())))),
        "path.is_dir" => n(|vm, a, _| Ok(Value::Bool(readable(vm, a)?.is_some_and(|p| p.is_dir())))),
        "path.is_symlink" => n(|vm, a, _| Ok(Value::Bool(readable(vm, a)?.is_some_and(|p| p.is_symlink())))),
        "path.metadata" | "fs::metadata" => n(|vm, a, _| metadata(vm, a, true)),
        "fs::symlink_metadata" => n(|vm, a, _| metadata(vm, a, false)),
        "path.read_dir" | "fs::read_dir" => n(|vm, a, _| read_dir(vm, a)),
        "direntry.path" => n(|vm, a, _| meta_field(vm, a, 0)),
        "direntry.file_name" => n(|vm, a, _| {
            let p = s(&meta_field(vm, a, 0)?)?;
            Ok(Value::str(Path::new(&p).file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()))
        }),
        "direntry.metadata" | "direntry.file_type" => n(|vm, a, _| {
            let p = s(&meta_field(vm, a, 1)?)?;
            let path = Path::new(&p);
            let Some(parent) = path.parent().and_then(Path::to_str) else {
                return Err(crate::vm::Trap::internal("DirEntry has no parent"));
            };
            let directory = match checked_path(vm, parent, Access::Read) {
                Ok(directory) => directory,
                Err(m) => return Ok(denied(m)),
            };
            let resolved = directory.join(path.file_name().unwrap_or_default());
            Ok(io_res(std::fs::symlink_metadata(resolved).map(|m| meta_value(&m))))
        }),
        "metadata.is_dir" | "filetype.is_dir" => n(|vm, a, _| meta_field(vm, a, 0)),
        "metadata.is_file" | "filetype.is_file" => n(|vm, a, _| meta_field(vm, a, 1)),
        "metadata.is_symlink" | "filetype.is_symlink" => n(|vm, a, _| meta_field(vm, a, 2)),
        "metadata.len" => n(|vm, a, _| meta_field(vm, a, 3)),
        "metadata.file_type" => n(|vm, a, _| vm.arg(a, 0)),
        // files
        "File::open" => n(|vm, a, _| open(vm, a, false)),
        "File::create" => n(|vm, a, _| open(vm, a, true)),
        "file.read" | "bufreader.read" => n(|vm, a, _| {
            let len = vv(&vm.arg(a, 1)?)?.v.len().min(1 << 20);
            vm.charge(len as u64 / 16 + 100)?;
            let mut buf = vec![0u8; len];
            match with_file(vm, a, |f| f.reader().read(&mut buf))? {
                Ok(k) => {
                    let r = vm.raw(a, 1);
                    vec_mut(vm, &r, |v| {
                        for (i, b) in buf[..k].iter().enumerate() {
                            v[i] = Value::Int(*b as i64);
                        }
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(k as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "file.read_to_string" | "bufreader.read_to_string" => n(|vm, a, _| {
            let mut text = String::new();
            match with_file(vm, a, |f| f.reader().read_to_string(&mut text))? {
                Ok(k) => {
                    vm.charge(k as u64 / 16 + 100)?;
                    charge_mem(k as u64)?;
                    let r = vm.raw(a, 1);
                    str_mut(vm, &r, |x| {
                        x.push_str(&text);
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(k as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "file.read_to_end" | "bufreader.read_to_end" => n(|vm, a, _| {
            let mut bytes = Vec::new();
            match with_file(vm, a, |f| f.reader().read_to_end(&mut bytes))? {
                Ok(k) => {
                    vm.charge(k as u64 / 16 + 100)?;
                    charge_mem((k * SLOT) as u64)?;
                    let r = vm.raw(a, 1);
                    vec_mut(vm, &r, |v| {
                        v.extend(bytes.iter().map(|b| Value::Int(*b as i64)));
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(k as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        "bufreader.read_line" => n(|vm, a, _| {
            let mut line = String::new();
            let r = with_file(vm, a, |f| match f {
                OpenFile::Buffered(b) => b.read_line(&mut line),
                OpenFile::Plain(_) => Err(not_open()),
            })?;
            match r {
                Ok(k) => {
                    vm.charge(k as u64 / 16 + 100)?;
                    charge_mem(k as u64)?;
                    let r = vm.raw(a, 1);
                    str_mut(vm, &r, |x| {
                        x.push_str(&line);
                        Ok(())
                    })?;
                    Ok(Value::ok(Value::Int(k as i64)))
                }
                Err(e) => Ok(Value::err(io_err(&e))),
            }
        }),
        // `lines(self)` consumes the reader: read the rest, then close the file
        "bufreader.lines" => n(|vm, a, _| {
            let id = handle(vm, a)?;
            let mut items = Vec::new();
            if let Some(OpenFile::Buffered(mut b)) = vm.files.remove(&id) {
                for l in b.by_ref().lines() {
                    vm.charge(20)?;
                    items.push(match l {
                        Ok(s) => {
                            vm.charge(s.len() as u64 / 16)?;
                            charge_mem((s.len() + SLOT) as u64)?;
                            Value::ok(Value::str(s))
                        }
                        Err(e) => Value::err(io_err(&e)),
                    });
                }
            }
            Ok(seq(items))
        }),
        "file.write" => n(|vm, a, _| {
            let data = bytes_arg(vm, a, 1)?;
            vm.charge(data.len() as u64 / 16 + 100)?;
            Ok(io_res(with_file(vm, a, |f| f.writer().write(&data))?.map(|k| Value::Int(k as i64))))
        }),
        "file.write_all" => n(|vm, a, _| {
            let data = bytes_arg(vm, a, 1)?;
            vm.charge(data.len() as u64 / 16 + 100)?;
            Ok(io_res(with_file(vm, a, |f| f.writer().write_all(&data))?.map(|()| Value::Unit)))
        }),
        "file.flush" => n(|vm, a, _| Ok(io_res(with_file(vm, a, |f| f.writer().flush())?.map(|()| Value::Unit)))),
        "file.sync_all" => n(|vm, a, _| Ok(io_res(with_file(vm, a, |f| f.file().sync_all())?.map(|()| Value::Unit)))),
        "file.metadata" => n(|vm, a, _| Ok(io_res(with_file(vm, a, |f| f.file().metadata())?.map(|m| meta_value(&m))))),
        "BufReader::new" => n(|vm, a, _| {
            let id = handle(vm, a)?;
            if let Some(OpenFile::Plain(f)) = vm.files.remove(&id) {
                vm.files.insert(id, OpenFile::Buffered(BufReader::new(f)));
            }
            Ok(Value::Int(id as i64))
        }),
        _ => None,
    }
}

/// `File::open` (`create == false`, `--allow-read`) / `File::create` (`--allow-write`).
fn open(vm: &mut Vm, a: Args, create: bool) -> VResult<Value> {
    let p = s(&vm.arg(a, 0)?)?;
    let real = match checked_path(vm, &p, if create { Access::Write } else { Access::Read }) {
        Ok(r) => r,
        Err(m) => return Ok(denied(m)),
    };
    let f = if create { File::create(&real) } else { File::open(&real) };
    Ok(match f {
        Ok(f) => Value::ok(add_file(vm, OpenFile::Plain(f))),
        Err(e) => Value::err(io_err(&e)),
    })
}
