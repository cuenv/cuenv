//! CUE `"path"` standard library package.

use rscue_core::value::{
    BottomKind, MaterializedList, MaterializedValue, ValidatorError, ValueView,
};

use crate::helpers::{require_str, require_string_list};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"path"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("path")
        .with_const("Unix", MaterializedValue::string("unix"))
        .with_const("Windows", MaterializedValue::string("windows"))
        .with_const("Plan9", MaterializedValue::string("plan9"))
        .with_fn("Base", 1..=2, |a| unary_os(a, "path.Base", path_base))
        .with_fn("Clean", 1..=2, |a| unary_os(a, "path.Clean", path_clean))
        .with_fn("Dir", 1..=2, |a| unary_os(a, "path.Dir", path_dir))
        .with_fn("Ext", 1..=2, |a| unary_os(a, "path.Ext", path_ext))
        .with_fn("IsAbs", 1..=2, is_abs)
        .with_fn("Join", 1..=2, join)
        .with_fn("Match", 2..=3, path_match)
        .with_fn("Rel", 2..=3, rel)
        .with_fn("Resolve", 2..=3, resolve)
        .with_fn("Split", 1..=2, split)
        .with_fn("SplitList", 2..=2, split_list)
        .with_fn("ToSlash", 2..=2, to_slash)
        .with_fn("FromSlash", 2..=2, from_slash)
        .with_fn("VolumeName", 1..=2, volume_name)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum OsKind {
    Unix,
    Windows,
    Plan9,
}

impl OsKind {
    fn parse(s: &str) -> Result<Self, ValidatorError> {
        match s {
            "unix" | "aix" | "android" | "darwin" | "dragonfly" | "freebsd" | "hurd"
            | "illumos" | "ios" | "js" | "linux" | "nacl" | "netbsd" | "openbsd" | "solaris"
            | "zos" => Ok(Self::Unix),
            "windows" => Ok(Self::Windows),
            "plan9" => Ok(Self::Plan9),
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("path: unknown OS {s:?}"),
            )),
        }
    }

    #[inline]
    fn sep(self) -> char {
        match self {
            Self::Windows => '\\',
            Self::Unix | Self::Plan9 => '/',
        }
    }

    #[inline]
    fn list_sep(self) -> char {
        match self {
            Self::Windows => ';',
            Self::Plan9 => '\0',
            Self::Unix => ':',
        }
    }

    #[inline]
    fn is_sep(self, b: u8) -> bool {
        match self {
            Self::Windows => b == b'\\' || b == b'/',
            Self::Unix | Self::Plan9 => b == b'/',
        }
    }

    fn volume_name_len(self, path: &str) -> usize {
        if self != Self::Windows {
            return 0;
        }
        let b = path.as_bytes();
        if b.len() < 2 {
            return 0;
        }
        if b[1] == b':' && b[0].is_ascii_alphabetic() {
            return 2;
        }
        // UNC paths: `\\host\share`
        if b.len() >= 5 && self.is_sep(b[0]) && self.is_sep(b[1]) && !self.is_sep(b[2]) {
            let mut rest = &b[2..];
            let mut len = 2;
            while !rest.is_empty() && !self.is_sep(rest[0]) {
                rest = &rest[1..];
                len += 1;
            }
            if rest.is_empty() {
                return 0;
            }
            rest = &rest[1..];
            len += 1;
            if rest.is_empty() || self.is_sep(rest[0]) {
                return 0;
            }
            while !rest.is_empty() && !self.is_sep(rest[0]) {
                rest = &rest[1..];
                len += 1;
            }
            return len;
        }
        0
    }

    fn is_abs(self, path: &str) -> bool {
        match self {
            Self::Unix => path.starts_with('/'),
            Self::Plan9 => path.starts_with('/') || path.starts_with('#'),
            Self::Windows => {
                let vol = self.volume_name_len(path);
                if vol > 0 {
                    let b = path.as_bytes();
                    if vol == 2 && b.get(2).is_some_and(|&c| self.is_sep(c)) {
                        return true;
                    }
                    if vol > 2 {
                        return true;
                    }
                }
                false
            }
        }
    }
}

fn opt_os(args: &[&dyn ValueView], idx: usize, default_os: &str) -> Result<OsKind, ValidatorError> {
    if let Some(arg) = args.get(idx) {
        let s = require_str(*arg, "path os")?;
        OsKind::parse(s)
    } else {
        OsKind::parse(default_os)
    }
}

fn unary_os<F>(
    args: &[&dyn ValueView],
    name: &str,
    op: F,
) -> Result<MaterializedValue, ValidatorError>
where
    F: FnOnce(&str, OsKind) -> String,
{
    let p = require_str(args[0], name)?;
    let os = opt_os(args, 1, "unix")?;
    Ok(MaterializedValue::string(op(p, os)))
}

fn path_clean(path: &str, os: OsKind) -> String {
    let vol_len = os.volume_name_len(path);
    let vol = &path[..vol_len];
    let body = &path[vol_len..];
    if body.is_empty() {
        if vol_len > 1 && os.is_sep(vol.as_bytes()[0]) {
            return format!("{}{}", from_slash_str(vol, os), os.sep());
        }
        return if vol.is_empty() {
            ".".to_string()
        } else {
            format!("{}.", from_slash_str(vol, os))
        };
    }

    let rooted = os.is_sep(body.as_bytes()[0]);
    let mut parts: Vec<&str> = Vec::new();
    for seg in body.split(|c: char| os.is_sep(c as u8)) {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !rooted {
                        parts.push("..");
                    }
                } else if !rooted {
                    parts.push("..");
                }
            }
            _ => parts.push(seg),
        }
    }

    let mut out = from_slash_str(vol, os);
    if rooted {
        out.push(os.sep());
    }
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            out.push(os.sep());
        }
        out.push_str(part);
    }
    if out.is_empty() { ".".to_string() } else { out }
}

fn from_slash_str(s: &str, os: OsKind) -> String {
    if os.sep() == '/' {
        s.to_string()
    } else {
        s.replace('/', "\\")
    }
}

fn to_slash_str(s: &str, os: OsKind) -> String {
    if os.sep() == '/' {
        s.to_string()
    } else {
        s.replace(os.sep(), "/")
    }
}

fn path_base(path: &str, os: OsKind) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let trimmed = path.trim_end_matches(|c: char| os.is_sep(c as u8));
    if trimmed.is_empty() {
        return os.sep().to_string();
    }
    let vol_len = os.volume_name_len(trimmed);
    let body = &trimmed[vol_len..];
    if body.is_empty() {
        return os.sep().to_string();
    }
    if let Some(pos) = body.rfind(|c: char| os.is_sep(c as u8)) {
        body[pos + 1..].to_string()
    } else {
        body.to_string()
    }
}

fn path_dir(path: &str, os: OsKind) -> String {
    let vol_len = os.volume_name_len(path);
    let vol = &path[..vol_len];
    let body = &path[vol_len..];
    let i = body.rfind(|c: char| os.is_sep(c as u8));
    let prefix = match i {
        Some(pos) => &body[..=pos],
        None => "",
    };
    let dir = path_clean(prefix, os);
    if dir == "." && vol_len > 2 {
        return from_slash_str(vol, os);
    }
    format!("{}{}", from_slash_str(vol, os), dir)
}

fn path_ext(path: &str, os: OsKind) -> String {
    let b = path.as_bytes();
    let mut i = b.len();
    while i > 0 {
        i -= 1;
        if os.is_sep(b[i]) {
            break;
        }
        if b[i] == b'.' {
            return path[i..].to_string();
        }
    }
    String::new()
}

fn is_abs(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let p = require_str(args[0], "path.IsAbs")?;
    let os = opt_os(args, 1, "unix")?;
    Ok(MaterializedValue::Bool(Some(os.is_abs(p))))
}

fn join(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let elems = require_string_list(args[0], "path.Join")?;
    let os = opt_os(args, 1, "unix")?;
    let non_empty: Vec<&str> = elems.into_iter().filter(|s| !s.is_empty()).collect();
    if non_empty.is_empty() {
        return Ok(MaterializedValue::string(""));
    }
    if os == OsKind::Windows {
        let first = non_empty[0];
        let mut last_char: Option<u8> = None;
        let mut joined = String::new();
        for elem in &non_empty {
            if let Some(prev) = last_char
                && prev != b'\\'
                && prev != b'/'
                && prev != b':'
            {
                joined.push('\\');
            }
            joined.push_str(elem);
            last_char = elem.as_bytes().last().copied();
        }
        let cleaned = path_clean(&joined, os);
        if first.starts_with("\\\\") && !cleaned.starts_with("\\\\") {
            return Ok(MaterializedValue::string(format!("\\{cleaned}")));
        }
        return Ok(MaterializedValue::string(cleaned));
    }
    let sep = os.sep().to_string();
    Ok(MaterializedValue::string(path_clean(
        &non_empty.join(&sep),
        os,
    )))
}

fn resolve(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let dir = require_str(args[0], "path.Resolve dir")?;
    let sub = require_str(args[1], "path.Resolve sub")?;
    let os = opt_os(args, 2, "unix")?;
    if os.is_abs(sub) || dir.is_empty() {
        return Ok(MaterializedValue::string(path_clean(sub, os)));
    }
    if sub.is_empty() {
        return Ok(MaterializedValue::string(path_clean(dir, os)));
    }
    let joined = format!("{}{}{}", dir, os.sep(), sub);
    Ok(MaterializedValue::string(path_clean(&joined, os)))
}

fn rel(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let base = require_str(args[0], "path.Rel base")?;
    let targ = require_str(args[1], "path.Rel targ")?;
    let os = opt_os(args, 2, "unix")?;

    let base_clean = path_clean(base, os);
    let targ_clean = path_clean(targ, os);
    if base_clean == targ_clean {
        return Ok(MaterializedValue::string("."));
    }
    let base_vol = &base_clean[..os.volume_name_len(&base_clean)];
    let targ_vol = &targ_clean[..os.volume_name_len(&targ_clean)];
    if !base_vol.eq_ignore_ascii_case(targ_vol) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("Rel: can't make {targ:?} relative to {base:?}"),
        ));
    }
    let base_body = &base_clean[base_vol.len()..];
    let targ_body = &targ_clean[targ_vol.len()..];
    if os.is_abs(base_body) != os.is_abs(targ_body) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("Rel: can't make {targ:?} relative to {base:?}"),
        ));
    }
    let base_segs: Vec<&str> = base_body
        .split(|c: char| os.is_sep(c as u8))
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let targ_segs: Vec<&str> = targ_body
        .split(|c: char| os.is_sep(c as u8))
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();

    let mut common = 0;
    while common < base_segs.len() && common < targ_segs.len() {
        let same = if os == OsKind::Windows {
            base_segs[common].eq_ignore_ascii_case(targ_segs[common])
        } else {
            base_segs[common] == targ_segs[common]
        };
        if !same {
            break;
        }
        common += 1;
    }

    if common < base_segs.len() && base_segs[common] == ".." {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("Rel: can't make {targ:?} relative to {base:?}"),
        ));
    }

    let mut rel_parts: Vec<&str> = vec![".."; base_segs.len() - common];
    rel_parts.extend_from_slice(&targ_segs[common..]);
    if rel_parts.is_empty() {
        Ok(MaterializedValue::string("."))
    } else {
        Ok(MaterializedValue::string(
            rel_parts.join(&os.sep().to_string()),
        ))
    }
}

fn split(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let path = require_str(args[0], "path.Split")?;
    let os = opt_os(args, 1, "unix")?;
    let vol_len = os.volume_name_len(path);
    let mut i = path.len();
    while i > vol_len && !os.is_sep(path.as_bytes()[i - 1]) {
        i -= 1;
    }
    let (dir, file) = path.split_at(i);
    Ok(MaterializedValue::List(MaterializedList::closed(vec![
        MaterializedValue::string(dir),
        MaterializedValue::string(file),
    ])))
}

fn split_list(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let path = require_str(args[0], "path.SplitList path")?;
    let os_s = require_str(args[1], "path.SplitList os")?;
    let os = OsKind::parse(os_s)?;
    if path.is_empty() {
        return Ok(MaterializedValue::List(
            MaterializedList::closed(Vec::new()),
        ));
    }
    let sep = os.list_sep();
    let elems = path.split(sep).map(MaterializedValue::string).collect();
    Ok(MaterializedValue::List(MaterializedList::closed(elems)))
}

fn to_slash(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let path = require_str(args[0], "path.ToSlash path")?;
    let os_s = require_str(args[1], "path.ToSlash os")?;
    let os = OsKind::parse(os_s)?;
    Ok(MaterializedValue::string(to_slash_str(path, os)))
}

fn from_slash(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let path = require_str(args[0], "path.FromSlash path")?;
    let os_s = require_str(args[1], "path.FromSlash os")?;
    let os = OsKind::parse(os_s)?;
    Ok(MaterializedValue::string(from_slash_str(path, os)))
}

fn volume_name(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let path = require_str(args[0], "path.VolumeName path")?;
    let os = opt_os(args, 1, "windows")?;
    let len = os.volume_name_len(path);
    Ok(MaterializedValue::string(from_slash_str(&path[..len], os)))
}

fn path_match(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pattern = require_str(args[0], "path.Match pattern")?;
    let name = require_str(args[1], "path.Match name")?;
    let os = opt_os(args, 2, "unix")?;
    let matched = filepath_match(pattern, name, os)?;
    Ok(MaterializedValue::Bool(Some(matched)))
}

fn filepath_match(mut pattern: &str, mut name: &str, os: OsKind) -> Result<bool, ValidatorError> {
    while !pattern.is_empty() {
        let (star, chunk, rest) = scan_chunk(pattern, os)?;
        pattern = rest;
        if star && chunk.is_empty() {
            return Ok(!name.chars().any(|c| c == os.sep()));
        }
        let (t, ok) = match_chunk(chunk, name, os)?;
        if ok && (t.is_empty() || !pattern.is_empty()) {
            name = t;
            continue;
        }
        if star {
            for (idx, ch) in name.char_indices() {
                if ch == os.sep() {
                    break;
                }
                let next_start = idx + ch.len_utf8();
                let (t2, ok2) = match_chunk(chunk, &name[next_start..], os)?;
                if ok2 && (!pattern.is_empty() || t2.is_empty()) {
                    name = t2;
                    // Continue outer Pattern loop
                    return filepath_match(pattern, name, os);
                }
            }
        }
        // Validate remaining chunks for bad pattern syntax even when match fails.
        while !pattern.is_empty() {
            let (_, _, r) = scan_chunk(pattern, os)?;
            pattern = r;
        }
        return Ok(false);
    }
    Ok(name.is_empty())
}

fn scan_chunk(mut pattern: &str, os: OsKind) -> Result<(bool, &str, &str), ValidatorError> {
    let mut star = false;
    if let Some(rest) = pattern.strip_prefix('*') {
        pattern = rest;
        star = true;
        if pattern.starts_with('*') {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                "'**' is not supported in patterns as of yet",
            ));
        }
    }
    let mut in_range = false;
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if os != OsKind::Windows => {
                if i + 1 < bytes.len() {
                    i += 1;
                }
            }
            b'[' => in_range = true,
            b']' => in_range = false,
            b'*' if !in_range => break,
            _ => {}
        }
        i += 1;
    }
    Ok((star, &pattern[..i], &pattern[i..]))
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn match_chunk<'a>(
    mut chunk: &str,
    mut s: &'a str,
    os: OsKind,
) -> Result<(&'a str, bool), ValidatorError> {
    let mut failed = false;
    while !chunk.is_empty() {
        if !failed && s.is_empty() {
            failed = true;
        }
        let b0 = chunk.as_bytes()[0];
        match b0 {
            b'[' => {
                let r = if failed {
                    '\0'
                } else {
                    let ch = s.chars().next().expect("non-empty");
                    s = &s[ch.len_utf8()..];
                    ch
                };
                chunk = &chunk[1..];
                let negated = if let Some(rest) = chunk.strip_prefix('^') {
                    chunk = rest;
                    true
                } else {
                    false
                };
                let mut matched = false;
                let mut nrange = 0;
                loop {
                    if chunk.starts_with(']') && nrange > 0 {
                        chunk = &chunk[1..];
                        break;
                    }
                    let (lo, rest) = get_esc(chunk, os)?;
                    chunk = rest;
                    let hi = if let Some(after_dash) = chunk.strip_prefix('-') {
                        let (hi_c, rest2) = get_esc(after_dash, os)?;
                        chunk = rest2;
                        hi_c
                    } else {
                        lo
                    };
                    if lo <= r && r <= hi {
                        matched = true;
                    }
                    nrange += 1;
                }
                if matched == negated {
                    failed = true;
                }
            }
            b'?' => {
                if !failed {
                    let ch = s.chars().next().expect("non-empty");
                    if ch == os.sep() {
                        failed = true;
                    }
                    s = &s[ch.len_utf8()..];
                }
                chunk = &chunk[1..];
            }
            b'\\' if os != OsKind::Windows => {
                chunk = &chunk[1..];
                if chunk.is_empty() {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        "syntax error in pattern",
                    ));
                }
                let p_ch = chunk.chars().next().expect("non-empty");
                if !failed {
                    let s_ch = s.chars().next().expect("non-empty");
                    if p_ch != s_ch {
                        failed = true;
                    }
                    s = &s[s_ch.len_utf8()..];
                }
                chunk = &chunk[p_ch.len_utf8()..];
            }
            _ => {
                let p_ch = chunk.chars().next().expect("non-empty");
                if !failed {
                    let s_ch = s.chars().next().expect("non-empty");
                    if p_ch != s_ch {
                        failed = true;
                    }
                    s = &s[s_ch.len_utf8()..];
                }
                chunk = &chunk[p_ch.len_utf8()..];
            }
        }
    }
    if failed {
        Ok(("", false))
    } else {
        Ok((s, true))
    }
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn get_esc(mut chunk: &str, os: OsKind) -> Result<(char, &str), ValidatorError> {
    if chunk.is_empty() || chunk.starts_with('-') || chunk.starts_with(']') {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "syntax error in pattern",
        ));
    }
    if chunk.starts_with('\\') && os != OsKind::Windows {
        chunk = &chunk[1..];
        if chunk.is_empty() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                "syntax error in pattern",
            ));
        }
    }
    let ch = chunk.chars().next().expect("non-empty");
    let rest = &chunk[ch.len_utf8()..];
    if rest.is_empty() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "syntax error in pattern",
        ));
    }
    Ok((ch, rest))
}
