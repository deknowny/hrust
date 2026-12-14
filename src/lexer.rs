//! Lexer: source text -> tokens with line:col positions.

use crate::diag::{Diag, Pos};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Lifetime(String),
    Int(u128, Option<String>),
    Float(f64, Option<String>),
    Str(String),
    Char(char),
    Byte(u8),
    Punct(&'static str),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
    /// 0 for source tokens; for tokens written in a `macro_rules!` body, the
    /// expansion depth (their `pos` is then the outermost invocation)
    pub gen: u16,
    /// where the token is written (differs from `pos` inside macro expansions)
    pub orig: Pos,
}

impl Token {
    pub fn new(tok: Tok, pos: Pos) -> Token {
        Token { tok, pos, gen: 0, orig: pos }
    }
}

const PUNCTS: &[&str] = &[
    "<<=", ">>=", "...", "..=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<",
    ">>", "..", "+", "-", "*", "/", "%", "^", "!", "&", "|", "=", "<", ">", "@", ".", ",", ";", ":", "#", "$", "?", "{", "}", "[", "]",
    "(", ")", "~",
];

pub fn lex(src: &str) -> Result<Vec<Token>, Diag> {
    lex_file(src, 0)
}

/// Lex a source file; positions carry the file id.
pub fn lex_file(src: &str, file: u32) -> Result<Vec<Token>, Diag> {
    let chars: Vec<char> = src.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut line = 1u32;
    let mut col = 1u32;
    macro_rules! adv {
        () => {{
            if chars[i] == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            i += 1;
        }};
    }
    // a shebang line (`#!/usr/bin/env -S hrust run`), as rustc skips it: `#!`
    // at the very start, not followed by `[` (an inner attribute `#![..]`)
    if chars.starts_with(&['#', '!']) && chars[2..].iter().find(|c| !c.is_whitespace()) != Some(&'[') {
        while i < chars.len() && chars[i] != '\n' {
            adv!();
        }
    }
    while i < chars.len() {
        let c = chars[i];
        let pos = Pos { line, col, file, site: None };
        if c.is_whitespace() {
            adv!();
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                adv!();
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            let mut depth = 0;
            loop {
                if i >= chars.len() {
                    return Err(Diag::new("H001", "unterminated block comment", pos));
                }
                if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                    depth += 1;
                    adv!();
                    adv!();
                } else if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    depth -= 1;
                    adv!();
                    adv!();
                    if depth == 0 {
                        break;
                    }
                } else {
                    adv!();
                }
            }
            continue;
        }
        // raw strings r"..." r#"..."#
        if c == 'r'
            && i + 1 < chars.len()
            && (chars[i + 1] == '"' || (chars[i + 1] == '#' && i + 2 < chars.len() && (chars[i + 2] == '"' || chars[i + 2] == '#')))
        {
            adv!();
            let mut hashes = 0;
            while chars[i] == '#' {
                hashes += 1;
                adv!();
            }
            if i >= chars.len() || chars[i] != '"' {
                return Err(Diag::new("H001", "malformed raw string", pos));
            }
            adv!();
            let mut s = String::new();
            loop {
                if i >= chars.len() {
                    return Err(Diag::new("H001", "unterminated raw string", pos));
                }
                if chars[i] == '"' {
                    let mut ok = true;
                    for k in 0..hashes {
                        if i + 1 + k >= chars.len() || chars[i + 1 + k] != '#' {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        adv!();
                        for _ in 0..hashes {
                            adv!();
                        }
                        break;
                    }
                }
                s.push(chars[i]);
                adv!();
            }
            toks.push(Token::new(Tok::Str(s), pos));
            continue;
        }
        if c == 'b' && i + 1 < chars.len() && chars[i + 1] == '\'' {
            adv!();
            adv!();
            let ch = lex_char_body(&chars, &mut i, &mut line, &mut col, pos)?;
            if i >= chars.len() || chars[i] != '\'' {
                return Err(Diag::new("H001", "unterminated byte literal", pos));
            }
            adv!();
            if (ch as u32) > 255 {
                return Err(Diag::new("H001", "non-ASCII byte literal", pos));
            }
            toks.push(Token::new(Tok::Byte(ch as u32 as u8), pos));
            continue;
        }
        if c == 'b' && i + 1 < chars.len() && chars[i + 1] == '"' {
            // byte string `b"..."`: the tokens of `&[b'.', ..]` (type `&[u8; N]`)
            adv!();
            adv!();
            let mut bytes = Vec::new();
            loop {
                if i >= chars.len() {
                    return Err(Diag::new("H001", "unterminated byte string literal", pos));
                }
                if chars[i] == '"' {
                    adv!();
                    break;
                }
                if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                    adv!();
                    while i < chars.len() && chars[i].is_whitespace() {
                        adv!();
                    }
                    continue;
                }
                let ch = lex_char_body(&chars, &mut i, &mut line, &mut col, pos)?;
                if (ch as u32) > 255 || (!ch.is_ascii() && chars.get(i.wrapping_sub(1)) == Some(&ch)) {
                    return Err(Diag::new("H001", "non-ASCII character in byte string literal", pos));
                }
                bytes.push(ch as u32 as u8);
            }
            toks.push(Token::new(Tok::Punct("&"), pos));
            toks.push(Token::new(Tok::Punct("["), pos));
            if bytes.is_empty() {
                toks.push(Token::new(Tok::Int(0, Some("u8".to_string())), pos));
                toks.push(Token::new(Tok::Punct(";"), pos));
                toks.push(Token::new(Tok::Int(0, None), pos));
            }
            for (k, b) in bytes.iter().enumerate() {
                if k > 0 {
                    toks.push(Token::new(Tok::Punct(","), pos));
                }
                toks.push(Token::new(Tok::Byte(*b), pos));
            }
            toks.push(Token::new(Tok::Punct("]"), pos));
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                adv!();
            }
            toks.push(Token::new(Tok::Ident(s), pos));
            continue;
        }
        if c.is_ascii_digit() {
            let after_dot = matches!(toks.last(), Some(Token { tok: Tok::Punct("."), .. }));
            let mut radix = 10;
            if c == '0' && i + 1 < chars.len() && matches!(chars[i + 1], 'x' | 'o' | 'b') {
                radix = match chars[i + 1] {
                    'x' => 16,
                    'o' => 8,
                    _ => 2,
                };
                adv!();
                adv!();
            }
            let mut digits = String::new();
            while i < chars.len() && (chars[i].is_digit(radix) || chars[i] == '_') {
                if chars[i] != '_' {
                    digits.push(chars[i]);
                }
                adv!();
            }
            let mut is_float = false;
            if radix == 10 && !after_dot && i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                is_float = true;
                digits.push('.');
                adv!();
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    if chars[i] != '_' {
                        digits.push(chars[i]);
                    }
                    adv!();
                }
            } else if radix == 10
                && !after_dot
                && i < chars.len()
                && chars[i] == '.'
                && !(i + 1 < chars.len() && (chars[i + 1] == '.' || chars[i + 1].is_alphabetic() || chars[i + 1] == '_'))
            {
                // `1.` float literal
                is_float = true;
                digits.push_str(".0");
                adv!();
            }
            if radix == 10 && !after_dot && i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let save = (i, line, col);
                let mut exp = String::from("e");
                adv!();
                if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                    exp.push(chars[i]);
                    adv!();
                }
                if i < chars.len() && chars[i].is_ascii_digit() {
                    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        if chars[i] != '_' {
                            exp.push(chars[i]);
                        }
                        adv!();
                    }
                    is_float = true;
                    digits.push_str(&exp);
                } else {
                    i = save.0;
                    line = save.1;
                    col = save.2;
                }
            }
            let mut suffix = None;
            if i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '_') {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    s.push(chars[i]);
                    adv!();
                }
                suffix = Some(s);
            }
            if matches!(suffix.as_deref(), Some("f32") | Some("f64")) {
                is_float = true;
            }
            if is_float {
                let v: f64 = digits.parse().map_err(|_| Diag::new("H001", "malformed float literal", pos))?;
                toks.push(Token::new(Tok::Float(v, suffix), pos));
            } else {
                let v = u128::from_str_radix(&digits, radix).map_err(|_| Diag::new("H001", "integer literal is too large", pos))?;
                toks.push(Token::new(Tok::Int(v, suffix), pos));
            }
            continue;
        }
        if c == '"' || (c == 'b' && i + 1 < chars.len() && chars[i + 1] == '"') {
            if c == 'b' {
                return Err(Diag::new("H010", "byte strings are not supported in v0", pos));
            }
            adv!();
            let mut s = String::new();
            loop {
                if i >= chars.len() {
                    return Err(Diag::new("H001", "unterminated string literal", pos));
                }
                if chars[i] == '"' {
                    adv!();
                    break;
                }
                if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                    adv!();
                    while i < chars.len() && chars[i].is_whitespace() {
                        adv!();
                    }
                    continue;
                }
                let ch = lex_char_body(&chars, &mut i, &mut line, &mut col, pos)?;
                s.push(ch);
            }
            toks.push(Token::new(Tok::Str(s), pos));
            continue;
        }
        if c == '\'' {
            // char literal or lifetime
            if i + 2 < chars.len() && chars[i + 1] != '\\' && chars[i + 2] == '\'' {
                adv!();
                let ch = chars[i];
                adv!();
                adv!();
                toks.push(Token::new(Tok::Char(ch), pos));
                continue;
            }
            if i + 1 < chars.len() && chars[i + 1] == '\\' {
                adv!();
                let ch = lex_char_body(&chars, &mut i, &mut line, &mut col, pos)?;
                if i >= chars.len() || chars[i] != '\'' {
                    return Err(Diag::new("H001", "unterminated char literal", pos));
                }
                adv!();
                toks.push(Token::new(Tok::Char(ch), pos));
                continue;
            }
            adv!();
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                adv!();
            }
            if s.is_empty() {
                return Err(Diag::new("H001", "malformed char literal", pos));
            }
            toks.push(Token::new(Tok::Lifetime(s), pos));
            continue;
        }
        let mut matched = None;
        for p in PUNCTS {
            // punctuation is ASCII: compare without allocating
            let n = p.len();
            if i + n <= chars.len() && p.bytes().zip(&chars[i..i + n]).all(|(b, &c)| b as char == c) {
                matched = Some(*p);
                break;
            }
        }
        match matched {
            Some(p) => {
                for _ in 0..p.len() {
                    adv!();
                }
                toks.push(Token::new(Tok::Punct(p), pos));
            }
            None => return Err(Diag::new("H001", format!("unexpected character `{}`", c), pos)),
        }
    }
    // rustc's end of file: after the last character, a final newline included
    let end = match chars.last() {
        Some('\n') => {
            Pos { line: line - 1, col: chars.iter().rev().skip(1).take_while(|&&c| c != '\n').count() as u32 + 2, file, site: None }
        }
        _ => Pos { line, col, file, site: None },
    };
    toks.push(Token::new(Tok::Eof, end));
    Ok(toks)
}

fn lex_char_body(chars: &[char], i: &mut usize, line: &mut u32, col: &mut u32, pos: Pos) -> Result<char, Diag> {
    let mut adv = |i: &mut usize| {
        if chars[*i] == '\n' {
            *line += 1;
            *col = 1;
        } else {
            *col += 1;
        }
        *i += 1;
    };
    if *i >= chars.len() {
        return Err(Diag::new("H001", "unexpected end of input", pos));
    }
    let c = chars[*i];
    if c != '\\' {
        adv(i);
        return Ok(c);
    }
    adv(i);
    if *i >= chars.len() {
        return Err(Diag::new("H001", "unexpected end of input", pos));
    }
    let e = chars[*i];
    adv(i);
    Ok(match e {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        '0' => '\0',
        '\\' => '\\',
        '\'' => '\'',
        '"' => '"',
        'x' => {
            let mut v = 0u32;
            for _ in 0..2 {
                if *i >= chars.len() {
                    return Err(Diag::new("H001", "bad escape", pos));
                }
                v = v * 16 + chars[*i].to_digit(16).ok_or_else(|| Diag::new("H001", "bad escape", pos))?;
                adv(i);
            }
            if v > 0x7f {
                return Err(Diag::new("H001", "out of range hex escape", pos));
            }
            char::from_u32(v).unwrap_or('\0')
        }
        'u' => {
            if *i >= chars.len() || chars[*i] != '{' {
                return Err(Diag::new("H001", "bad unicode escape", pos));
            }
            adv(i);
            let mut v = 0u32;
            while *i < chars.len() && chars[*i] != '}' {
                if chars[*i] != '_' {
                    v = v
                        .saturating_mul(16)
                        .saturating_add(chars[*i].to_digit(16).ok_or_else(|| Diag::new("H001", "bad unicode escape", pos))?);
                }
                adv(i);
            }
            if *i >= chars.len() {
                return Err(Diag::new("H001", "bad unicode escape", pos));
            }
            adv(i);
            char::from_u32(v).ok_or_else(|| Diag::new("H001", "invalid unicode escape", pos))?
        }
        _ => return Err(Diag::new("H001", format!("unknown character escape `{}`", e), pos)),
    })
}
