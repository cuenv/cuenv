//! CUE `"strings"` standard library package.

use std::sync::Arc;

use rscue_core::num::CueInt;
use rscue_core::value::{
    BottomKind, MaterializedList, MaterializedValue, ValidatorConstraint, ValidatorError,
    ValueKind, ValueView,
};

use crate::helpers::{require_bytes_or_str, require_i64, require_str, require_string_list};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, ParameterizedValidatorBuiltinNewArgs,
    StdlibPackage,
};

const MAX_REPEAT_COUNT: i64 = 10_000_000;

/// Builds the `"strings"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("strings")
        .with_fn("ByteAt", 2..=2, byte_at)
        .with_fn("ByteSlice", 3..=3, byte_slice)
        .with_fn("Runes", 1..=1, runes)
        .with_fn("Repeat", 2..=2, repeat)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "MinRunes",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let min = require_i64(args[0], "strings.MinRunes min")?;
                    Ok(Arc::new(RuneBoundValidator {
                        is_min: true,
                        limit: min,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "MaxRunes",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let max = require_i64(args[0], "strings.MaxRunes max")?;
                    Ok(Arc::new(RuneBoundValidator {
                        is_min: false,
                        limit: max,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "MinBytes",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let min = require_i64(args[0], "strings.MinBytes min")?;
                    Ok(Arc::new(ByteBoundValidator {
                        is_min: true,
                        limit: min,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "MaxBytes",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let max = require_i64(args[0], "strings.MaxBytes max")?;
                    Ok(Arc::new(ByteBoundValidator {
                        is_min: false,
                        limit: max,
                    }))
                },
            },
        ))
        .with_fn("ToTitle", 1..=1, to_title)
        .with_fn("ToCamel", 1..=1, to_camel)
        .with_fn("SliceRunes", 3..=3, slice_runes)
        .with_fn("Compare", 2..=2, compare)
        .with_fn("Count", 2..=2, count)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "Contains",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let sub = require_str(args[0], "strings.Contains substr")?.to_string();
                    Ok(Arc::new(StringPredicateValidator {
                        fn_name: "strings.Contains",
                        arg: sub,
                        kind: StringPredKind::Contains,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "ContainsAny",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let chars = require_str(args[0], "strings.ContainsAny chars")?.to_string();
                    Ok(Arc::new(StringPredicateValidator {
                        fn_name: "strings.ContainsAny",
                        arg: chars,
                        kind: StringPredKind::ContainsAny,
                    }))
                },
            },
        ))
        .with_fn("Index", 2..=2, index)
        .with_fn("LastIndex", 2..=2, last_index)
        .with_fn("IndexAny", 2..=2, index_any)
        .with_fn("LastIndexAny", 2..=2, last_index_any)
        .with_fn("SplitN", 3..=3, split_n)
        .with_fn("SplitAfterN", 3..=3, split_after_n)
        .with_fn("Split", 2..=2, split)
        .with_fn("SplitAfter", 2..=2, split_after)
        .with_fn("Fields", 1..=1, fields)
        .with_fn("Join", 2..=2, join)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "HasPrefix",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let p = require_str(args[0], "strings.HasPrefix prefix")?.to_string();
                    Ok(Arc::new(StringPredicateValidator {
                        fn_name: "strings.HasPrefix",
                        arg: p,
                        kind: StringPredKind::HasPrefix,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "strings",
                symbol: "HasSuffix",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let p = require_str(args[0], "strings.HasSuffix suffix")?.to_string();
                    Ok(Arc::new(StringPredicateValidator {
                        fn_name: "strings.HasSuffix",
                        arg: p,
                        kind: StringPredKind::HasSuffix,
                    }))
                },
            },
        ))
        .with_fn("ToUpper", 1..=1, to_upper)
        .with_fn("ToLower", 1..=1, to_lower)
        .with_fn("Trim", 2..=2, trim)
        .with_fn("TrimLeft", 2..=2, trim_left)
        .with_fn("TrimRight", 2..=2, trim_right)
        .with_fn("TrimSpace", 1..=1, trim_space)
        .with_fn("TrimPrefix", 2..=2, trim_prefix)
        .with_fn("TrimSuffix", 2..=2, trim_suffix)
        .with_fn("Replace", 4..=4, replace)
}

#[derive(Debug)]
struct RuneBoundValidator {
    is_min: bool,
    limit: i64,
}

impl ValidatorConstraint for RuneBoundValidator {
    fn name(&self) -> &str {
        if self.is_min {
            "strings.MinRunes"
        } else {
            "strings.MaxRunes"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.name())?;
        let count = i64::try_from(s.chars().count()).unwrap_or(i64::MAX);
        let ok = if self.is_min {
            count >= self.limit
        } else {
            count <= self.limit
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "invalid value {s:?} (does not satisfy {})",
                self.describe()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}({})", self.name(), self.limit)
    }
}

#[derive(Debug)]
struct ByteBoundValidator {
    is_min: bool,
    limit: i64,
}

impl ValidatorConstraint for ByteBoundValidator {
    fn name(&self) -> &str {
        if self.is_min {
            "strings.MinBytes"
        } else {
            "strings.MaxBytes"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.name())?;
        let count = i64::try_from(s.len()).unwrap_or(i64::MAX);
        let ok = if self.is_min {
            count >= self.limit
        } else {
            count <= self.limit
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "invalid value {s:?} (does not satisfy {})",
                self.describe()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}({})", self.name(), self.limit)
    }
}

#[derive(Copy, Clone, Debug)]
enum StringPredKind {
    Contains,
    ContainsAny,
    HasPrefix,
    HasSuffix,
}

#[derive(Debug)]
struct StringPredicateValidator {
    fn_name: &'static str,
    arg: String,
    kind: StringPredKind,
}

impl ValidatorConstraint for StringPredicateValidator {
    fn name(&self) -> &str {
        self.fn_name
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.fn_name)?;
        let ok = match self.kind {
            StringPredKind::Contains => s.contains(&self.arg),
            StringPredKind::ContainsAny => self.arg.chars().any(|c| s.contains(c)),
            StringPredKind::HasPrefix => s.starts_with(&self.arg),
            StringPredKind::HasSuffix => s.ends_with(&self.arg),
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "invalid value {s:?} (does not satisfy {})",
                self.describe()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}({:?})", self.fn_name, self.arg)
    }
}

fn byte_at(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let b = require_bytes_or_str(args[0], "strings.ByteAt arg 0")?;
    let i = require_i64(args[1], "strings.ByteAt arg 1")?;
    if i < 0 || usize::try_from(i).unwrap_or(0) >= b.len() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "index out of range",
        ));
    }
    Ok(MaterializedValue::Int(Some(CueInt::Small(i128::from(
        b[usize::try_from(i).unwrap_or(0)],
    )))))
}

fn byte_slice(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let b = require_bytes_or_str(args[0], "strings.ByteSlice arg 0")?;
    let start = require_i64(args[1], "strings.ByteSlice start")?;
    let end = require_i64(args[2], "strings.ByteSlice end")?;
    if start < 0 || start > end || usize::try_from(end).unwrap_or(0) > b.len() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "index out of range",
        ));
    }
    Ok(MaterializedValue::bytes(
        b[usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0)].to_vec(),
    ))
}

fn runes(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Runes arg 0")?;
    let elems = s
        .chars()
        .map(|c| MaterializedValue::Int(Some(CueInt::Small(i128::from(c as u32)))))
        .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(elems)))
}

fn repeat(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Repeat arg 0")?;
    let count = require_i64(args[1], "strings.Repeat count")?;
    if count < 0 {
        return Err(ValidatorError::new(BottomKind::EvalError, "negative count"));
    }
    if count > MAX_REPEAT_COUNT {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("count {count} exceeds limit of {MAX_REPEAT_COUNT}"),
        ));
    }
    Ok(MaterializedValue::string(
        s.repeat(usize::try_from(count).unwrap_or(0)),
    ))
}

#[inline]
fn to_title_char(ch: char) -> char {
    match ch {
        '\u{01C4}' | '\u{01C6}' => '\u{01C5}',
        '\u{01C7}' | '\u{01C9}' => '\u{01C8}',
        '\u{01CA}' | '\u{01CC}' => '\u{01CB}',
        '\u{01F1}' | '\u{01F3}' => '\u{01F2}',
        _ => ch.to_uppercase().next().unwrap_or(ch),
    }
}

fn to_title(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.ToTitle arg 0")?;
    let mut out = String::with_capacity(s.len());
    let mut prev = ' ';
    for ch in s.chars() {
        if prev.is_whitespace() {
            out.push(to_title_char(ch));
        } else {
            out.push(ch);
        }
        prev = ch;
    }
    Ok(MaterializedValue::string(out))
}

fn to_camel(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.ToCamel arg 0")?;
    let mut out = String::with_capacity(s.len());
    let mut prev = ' ';
    for ch in s.chars() {
        if prev.is_whitespace() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
        prev = ch;
    }
    Ok(MaterializedValue::string(out))
}

fn slice_runes(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.SliceRunes arg 0")?;
    let start = require_i64(args[1], "strings.SliceRunes start")?;
    let end = require_i64(args[2], "strings.SliceRunes end")?;
    let rune_vec: Vec<char> = s.chars().collect();
    if start < 0 || start > end || usize::try_from(end).unwrap_or(0) > rune_vec.len() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "index out of range",
        ));
    }
    let out: String = rune_vec
        [usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0)]
        .iter()
        .collect();
    Ok(MaterializedValue::string(out))
}

fn compare(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_str(args[0], "strings.Compare arg 0")?;
    let b = require_str(args[1], "strings.Compare arg 1")?;
    let ord = match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    };
    Ok(MaterializedValue::int(ord))
}

fn count(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Count arg 0")?;
    let substr = require_str(args[1], "strings.Count arg 1")?;
    let n = if substr.is_empty() {
        1 + s.chars().count()
    } else {
        s.matches(substr).count()
    };
    Ok(MaterializedValue::Int(Some(CueInt::Small(n as i128))))
}

fn index(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Index arg 0")?;
    let substr = require_str(args[1], "strings.Index arg 1")?;
    let res = s
        .find(substr)
        .map_or(-1, |idx| i64::try_from(idx).unwrap_or(i64::MAX));
    Ok(MaterializedValue::int(res))
}

fn last_index(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.LastIndex arg 0")?;
    let substr = require_str(args[1], "strings.LastIndex arg 1")?;
    let res = s
        .rfind(substr)
        .map_or(-1, |idx| i64::try_from(idx).unwrap_or(i64::MAX));
    Ok(MaterializedValue::int(res))
}

fn index_any(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.IndexAny arg 0")?;
    let chars = require_str(args[1], "strings.IndexAny arg 1")?;
    if chars.is_empty() {
        return Ok(MaterializedValue::int(-1));
    }
    let res = s
        .char_indices()
        .find(|(_, c)| chars.contains(*c))
        .map_or(-1, |(idx, _)| i64::try_from(idx).unwrap_or(i64::MAX));
    Ok(MaterializedValue::int(res))
}

fn last_index_any(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.LastIndexAny arg 0")?;
    let chars = require_str(args[1], "strings.LastIndexAny arg 1")?;
    if chars.is_empty() {
        return Ok(MaterializedValue::int(-1));
    }
    let res = s
        .char_indices()
        .rfind(|(_, c)| chars.contains(*c))
        .map_or(-1, |(idx, _)| i64::try_from(idx).unwrap_or(i64::MAX));
    Ok(MaterializedValue::int(res))
}

fn go_explode(s: &str, n: i64) -> Vec<String> {
    if s.is_empty() || n == 0 {
        return Vec::new();
    }
    if n < 0 {
        return s.chars().map(|c| c.to_string()).collect();
    }
    let max_parts = usize::try_from(n).unwrap_or(0);
    let mut out = Vec::new();
    let mut iter = s.char_indices().peekable();
    while out.len() + 1 < max_parts {
        let Some((start, ch)) = iter.next() else {
            break;
        };
        let end = start + ch.len_utf8();
        out.push(s[start..end].to_string());
    }
    if let Some(&(rest_start, _)) = iter.peek() {
        out.push(s[rest_start..].to_string());
    }
    out
}

struct GoSplitNArgs<'a0, 'a1> {
    s: &'a0 str,
    sep: &'a1 str,
    sep_save: usize,
    n: i64,
}

fn go_split_n(
    GoSplitNArgs {
        s,
        sep,
        sep_save,
        n,
    }: GoSplitNArgs<'_, '_>,
) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    if sep.is_empty() {
        return go_explode(s, n);
    }
    let max_parts = if n < 0 {
        usize::MAX
    } else {
        usize::try_from(n).unwrap_or(0)
    };
    let mut out = Vec::new();
    let mut rest = s;
    while out.len() + 1 < max_parts {
        let Some(pos) = rest.find(sep) else {
            break;
        };
        out.push(rest[..pos + sep_save].to_string());
        rest = &rest[pos + sep.len()..];
    }
    out.push(rest.to_string());
    out
}

fn split_n(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.SplitN arg 0")?;
    let sep = require_str(args[1], "strings.SplitN sep")?;
    let n = require_i64(args[2], "strings.SplitN n")?;
    let parts = go_split_n(GoSplitNArgs {
        s,
        sep,
        sep_save: 0,
        n,
    })
    .into_iter()
    .map(MaterializedValue::string)
    .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(parts)))
}

fn split_after_n(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.SplitAfterN arg 0")?;
    let sep = require_str(args[1], "strings.SplitAfterN sep")?;
    let n = require_i64(args[2], "strings.SplitAfterN n")?;
    let parts = go_split_n(GoSplitNArgs {
        s,
        sep,
        sep_save: sep.len(),
        n,
    })
    .into_iter()
    .map(MaterializedValue::string)
    .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(parts)))
}

fn split(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Split arg 0")?;
    let sep = require_str(args[1], "strings.Split sep")?;
    let parts = go_split_n(GoSplitNArgs {
        s,
        sep,
        sep_save: 0,
        n: -1,
    })
    .into_iter()
    .map(MaterializedValue::string)
    .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(parts)))
}

fn split_after(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.SplitAfter arg 0")?;
    let sep = require_str(args[1], "strings.SplitAfter sep")?;
    let parts = go_split_n(GoSplitNArgs {
        s,
        sep,
        sep_save: sep.len(),
        n: -1,
    })
    .into_iter()
    .map(MaterializedValue::string)
    .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(parts)))
}

fn fields(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Fields arg 0")?;
    let parts = s
        .split_whitespace()
        .map(MaterializedValue::string)
        .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(parts)))
}

fn join(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let elems = require_string_list(args[0], "strings.Join elems")?;
    let sep = require_str(args[1], "strings.Join sep")?;
    Ok(MaterializedValue::string(elems.join(sep)))
}

fn to_upper(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.ToUpper arg 0")?;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        // Go unicode.ToUpper maps 1-to-1 (`"ß"` stays `"ß"` rather than expanding to `"SS"`).
        let mut up = ch.to_uppercase();
        if up.clone().count() == 1 {
            out.push(up.next().unwrap_or(ch));
        } else {
            out.push(ch);
        }
    }
    Ok(MaterializedValue::string(out))
}

fn to_lower(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.ToLower arg 0")?;
    Ok(MaterializedValue::string(s.to_lowercase()))
}

fn trim(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Trim arg 0")?;
    let cutset = require_str(args[1], "strings.Trim cutset")?;
    Ok(MaterializedValue::string(
        s.trim_matches(|c| cutset.contains(c)),
    ))
}

fn trim_left(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.TrimLeft arg 0")?;
    let cutset = require_str(args[1], "strings.TrimLeft cutset")?;
    Ok(MaterializedValue::string(
        s.trim_start_matches(|c| cutset.contains(c)),
    ))
}

fn trim_right(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.TrimRight arg 0")?;
    let cutset = require_str(args[1], "strings.TrimRight cutset")?;
    Ok(MaterializedValue::string(
        s.trim_end_matches(|c| cutset.contains(c)),
    ))
}

fn trim_space(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.TrimSpace arg 0")?;
    Ok(MaterializedValue::string(s.trim()))
}

fn trim_prefix(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.TrimPrefix arg 0")?;
    let prefix = require_str(args[1], "strings.TrimPrefix prefix")?;
    Ok(MaterializedValue::string(
        s.strip_prefix(prefix).unwrap_or(s),
    ))
}

fn trim_suffix(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.TrimSuffix arg 0")?;
    let suffix = require_str(args[1], "strings.TrimSuffix suffix")?;
    Ok(MaterializedValue::string(
        s.strip_suffix(suffix).unwrap_or(s),
    ))
}

fn replace(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strings.Replace s")?;
    let old = require_str(args[1], "strings.Replace old")?;
    let new = require_str(args[2], "strings.Replace new")?;
    let n = require_i64(args[3], "strings.Replace n")?;

    if old == new || n == 0 {
        return Ok(MaterializedValue::string(s));
    }
    if old.is_empty() {
        let max_repl = if n < 0 {
            usize::MAX
        } else {
            usize::try_from(n).unwrap_or(0)
        };
        let mut out =
            String::with_capacity(s.len() + new.len() * (s.chars().count() + 1).min(max_repl));
        let mut count = 0usize;
        if count < max_repl {
            out.push_str(new);
            count += 1;
        }
        for ch in s.chars() {
            out.push(ch);
            if count < max_repl {
                out.push_str(new);
                count += 1;
            }
        }
        return Ok(MaterializedValue::string(out));
    }
    let out = if n < 0 {
        s.replace(old, new)
    } else {
        s.replacen(old, new, usize::try_from(n).unwrap_or(0))
    };
    Ok(MaterializedValue::string(out))
}
