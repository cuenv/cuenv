//! CUE `"regexp"` standard library package.

use std::sync::Arc;

use regex::Regex;
use rscue_core::value::{
    BottomKind, MaterializedList, MaterializedStruct, MaterializedValue, ValidatorConstraint,
    ValidatorError, ValidatorFn, ValueKind, ValueView,
};

use crate::helpers::{require_i64, require_str};
use crate::traits::{
    BuiltinFn, BuiltinMode, DefaultStdlibPackage, StdlibPackage, ZeroArgValidatorBuiltin,
    ZeroArgValidatorBuiltinNewArgs,
};

/// Builds the `"regexp"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("regexp")
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "regexp",
                symbol: "Valid",
                constraint: RegexpValidValidator,
                error_on_direct_false: true,
            },
        ))
        .with_fn("Find", 2..=2, find)
        .with_fn("FindAll", 3..=3, find_all)
        .with_fn("FindSubmatch", 2..=2, find_submatch)
        .with_fn("FindAllSubmatch", 3..=3, find_all_submatch)
        .with_fn("FindNamedSubmatch", 2..=2, find_named_submatch)
        .with_fn("FindAllNamedSubmatch", 3..=3, find_all_named_submatch)
        .with_builtin(MatchBuiltin)
        .with_fn("ReplaceAll", 3..=3, replace_all)
        .with_fn("ReplaceAllLiteral", 3..=3, replace_all_literal)
        .with_fn("QuoteMeta", 1..=1, quote_meta)
}

fn compile_regex(pattern: &str) -> Result<Regex, ValidatorError> {
    Regex::new(pattern).map_err(|e| {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("regexp: invalid pattern: {e}"),
        )
    })
}

#[derive(Debug)]
struct RegexpValidValidator;

impl ValidatorConstraint for RegexpValidValidator {
    fn name(&self) -> &str {
        "regexp.Valid"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let pat = require_str(value, "regexp.Valid")?;
        compile_regex(pat)?;
        Ok(())
    }

    fn describe(&self) -> String {
        "regexp.Valid()".to_string()
    }
}

/// `regexp.Match(pattern, s)`: whether `s` contains a match of `pattern`.
///
/// The pattern comes first, as in CUE. CUE's constraint form takes the
/// *value* as the first argument, so `v & regexp.Match(s)` asks whether `s`
/// contains a match of the pattern `v`. Both are kept exactly as CUE has them
/// so that a project selects the same tasks on either evaluator.
#[derive(Debug)]
struct MatchBuiltin;

impl ValidatorFn for MatchBuiltin {
    fn name(&self) -> &str {
        "regexp.Match"
    }

    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
        match args {
            [subject] => Ok(MaterializedValue::Validator(subject_validator(*subject)?)),
            [pattern, subject] => {
                let pattern = require_str(*pattern, "regexp.Match pattern")?;
                let subject = require_str(*subject, "regexp.Match s")?;
                Ok(MaterializedValue::Bool(Some(
                    compile_regex(pattern)?.is_match(subject),
                )))
            }
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected 1 or 2 arguments in call to regexp.Match, got {}",
                    args.len()
                ),
            )),
        }
    }

    fn as_validator(
        &self,
        args: &[&dyn ValueView],
    ) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
        match args {
            [subject] => subject_validator(*subject),
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected 1 argument for validator regexp.Match, got {}",
                    args.len()
                ),
            )),
        }
    }
}

impl BuiltinFn for MatchBuiltin {
    fn symbol_name(&self) -> &str {
        "Match"
    }

    fn package_path(&self) -> &str {
        "regexp"
    }

    fn mode(&self) -> BuiltinMode {
        BuiltinMode::Validator
    }

    fn arity(&self) -> (usize, usize) {
        (1, 2)
    }
}

fn subject_validator(
    subject: &dyn ValueView,
) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
    Ok(Arc::new(RegexpMatchValidator {
        subject: require_str(subject, "regexp.Match s")?.to_string(),
    }))
}

/// The value being constrained is the pattern; `subject` is the string it
/// has to match.
#[derive(Debug)]
struct RegexpMatchValidator {
    subject: String,
}

impl ValidatorConstraint for RegexpMatchValidator {
    fn name(&self) -> &str {
        "regexp.Match"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let pattern = require_str(value, "regexp.Match")?;
        if compile_regex(pattern)?.is_match(&self.subject) {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "string {:?} does not match {pattern:?}",
                self.subject
            )))
        }
    }

    fn describe(&self) -> String {
        format!("regexp.Match({:?})", self.subject)
    }
}

fn find(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.Find pattern")?;
    let s = require_str(args[1], "regexp.Find s")?;
    let re = compile_regex(pat)?;
    let m = re
        .find(s)
        .ok_or_else(|| ValidatorError::conflict("no match"))?;
    Ok(MaterializedValue::string(m.as_str()))
}

fn find_all(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.FindAll pattern")?;
    let s = require_str(args[1], "regexp.FindAll s")?;
    let n = require_i64(args[2], "regexp.FindAll n")?;
    let re = compile_regex(pat)?;
    if n == 0 {
        return Err(ValidatorError::conflict("no match"));
    }
    let limit = if n < 0 {
        usize::MAX
    } else {
        usize::try_from(n).unwrap_or(0)
    };
    let matches: Vec<MaterializedValue> = re
        .find_iter(s)
        .take(limit)
        .map(|m| MaterializedValue::string(m.as_str()))
        .collect();
    if matches.is_empty() {
        return Err(ValidatorError::conflict("no match"));
    }
    Ok(MaterializedValue::List(MaterializedList::closed(matches)))
}

fn find_submatch(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.FindSubmatch pattern")?;
    let s = require_str(args[1], "regexp.FindSubmatch s")?;
    let re = compile_regex(pat)?;
    let caps = re
        .captures(s)
        .ok_or_else(|| ValidatorError::conflict("no match"))?;
    let out: Vec<MaterializedValue> = caps
        .iter()
        .map(|m| MaterializedValue::string(m.map_or("", |x| x.as_str())))
        .collect();
    Ok(MaterializedValue::List(MaterializedList::closed(out)))
}

fn find_all_submatch(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.FindAllSubmatch pattern")?;
    let s = require_str(args[1], "regexp.FindAllSubmatch s")?;
    let n = require_i64(args[2], "regexp.FindAllSubmatch n")?;
    let re = compile_regex(pat)?;
    if n == 0 {
        return Err(ValidatorError::conflict("no match"));
    }
    let limit = if n < 0 {
        usize::MAX
    } else {
        usize::try_from(n).unwrap_or(0)
    };
    let mut out = Vec::new();
    for caps in re.captures_iter(s).take(limit) {
        let row: Vec<MaterializedValue> = caps
            .iter()
            .map(|m| MaterializedValue::string(m.map_or("", |x| x.as_str())))
            .collect();
        out.push(MaterializedValue::List(MaterializedList::closed(row)));
    }
    if out.is_empty() {
        return Err(ValidatorError::conflict("no match"));
    }
    Ok(MaterializedValue::List(MaterializedList::closed(out)))
}

fn find_named_submatch(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.FindNamedSubmatch pattern")?;
    let s = require_str(args[1], "regexp.FindNamedSubmatch s")?;
    let re = compile_regex(pat)?;
    let caps = re
        .captures(s)
        .ok_or_else(|| ValidatorError::conflict("no match"))?;
    let mut st = MaterializedStruct::new();
    for name in re.capture_names().flatten() {
        let val = caps.name(name).map_or("", |m| m.as_str());
        st = st.with_field(name, MaterializedValue::string(val));
    }
    Ok(MaterializedValue::Struct(st))
}

fn find_all_named_submatch(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.FindAllNamedSubmatch pattern")?;
    let s = require_str(args[1], "regexp.FindAllNamedSubmatch s")?;
    let n = require_i64(args[2], "regexp.FindAllNamedSubmatch n")?;
    let re = compile_regex(pat)?;
    if n == 0 {
        return Err(ValidatorError::conflict("no match"));
    }
    let limit = if n < 0 {
        usize::MAX
    } else {
        usize::try_from(n).unwrap_or(0)
    };
    let names: Vec<&str> = re.capture_names().flatten().collect();
    let mut out = Vec::new();
    for caps in re.captures_iter(s).take(limit) {
        let mut st = MaterializedStruct::new();
        for &name in &names {
            let val = caps.name(name).map_or("", |m| m.as_str());
            st = st.with_field(name, MaterializedValue::string(val));
        }
        out.push(MaterializedValue::Struct(st));
    }
    if out.is_empty() {
        return Err(ValidatorError::conflict("no match"));
    }
    Ok(MaterializedValue::List(MaterializedList::closed(out)))
}

fn replace_all(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.ReplaceAll pattern")?;
    let src = require_str(args[1], "regexp.ReplaceAll src")?;
    let repl = require_str(args[2], "regexp.ReplaceAll repl")?;
    let re = compile_regex(pat)?;
    Ok(MaterializedValue::string(
        re.replace_all(src, repl).into_owned(),
    ))
}

fn replace_all_literal(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let pat = require_str(args[0], "regexp.ReplaceAllLiteral pattern")?;
    let src = require_str(args[1], "regexp.ReplaceAllLiteral src")?;
    let repl = require_str(args[2], "regexp.ReplaceAllLiteral repl")?;
    let re = compile_regex(pat)?;
    Ok(MaterializedValue::string(
        re.replace_all(src, regex::NoExpand(repl)).into_owned(),
    ))
}

fn quote_meta(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "regexp.QuoteMeta s")?;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    Ok(MaterializedValue::string(out))
}
