//! The module file's dependency on cuenv.
//!
//! CUE publishes a module as 1.0.0 only when its path says `@v1`, so the 1.0
//! schema lives under `github.com/cuenv/cuenv@v1`. A project that still
//! depends on `@v0` moves with its configuration: the key changes and the
//! version becomes the first 1.x release. Imports are unversioned and stay.

/// The module path with the old major version.
const OLD_KEY: &str = "\"github.com/cuenv/cuenv@v0\"";
/// The module path with the new major version.
const NEW_KEY: &str = "\"github.com/cuenv/cuenv@v1\"";
/// The version a migrated project depends on.
pub(super) const FIRST_VERSION: &str = "v1.0.0";

/// The module file with the dependency on `@v1`, `None` when it needs no
/// change, or why it cannot be changed safely.
pub(super) fn update(text: &str) -> Result<Option<String>, String> {
    let Some(key_at) = text.find(OLD_KEY) else {
        return Ok(None);
    };
    let value_at = key_at + OLD_KEY.len();
    let end = entry_end(text, value_at).ok_or_else(|| {
        "the `@v0` dependency on cuenv is not a struct or a `v:` field".to_string()
    })?;
    let line_start = text[..key_at].rfind('\n').map_or(0, |at| at + 1);
    let on_own_line = text[line_start..key_at].trim().is_empty();

    if text.contains(NEW_KEY) {
        // Both majors are listed: CUE cannot choose between them, so the
        // old one goes.
        if !on_own_line {
            return Err(
                "the `@v0` and `@v1` dependencies on cuenv are both listed and the `@v0` one shares a line with other fields; delete it by hand".to_string(),
            );
        }
        return Ok(remove_entry(text, OLD_KEY));
    }

    let entry = &text[value_at..end];
    let entry = replace_version(entry).ok_or_else(|| {
        "the `@v0` dependency on cuenv has no `v:` version to move to 1.0".to_string()
    })?;
    Ok(Some(format!(
        "{}{NEW_KEY}{entry}{}",
        &text[..key_at],
        &text[end..]
    )))
}

/// Whether the module lists both majors of cuenv, which is what
/// `cue mod get github.com/cuenv/cuenv@latest` leaves behind. CUE cannot
/// choose between them, so such a module does not evaluate as it is.
pub(super) fn lists_both_majors(text: &str) -> bool {
    text.contains(OLD_KEY) && text.contains(NEW_KEY)
}

/// The module file with the `@v1` entry removed, so that a module that lists
/// both majors evaluates against the `@v0` schema and its old `env` can be
/// read. `None` unless both are listed.
pub(super) fn old_schema_only(text: &str) -> Option<String> {
    if !lists_both_majors(text) {
        return None;
    }
    remove_entry(text, NEW_KEY)
}

/// The module file as the migration leaves it when both majors are listed:
/// the `@v0` entry removed. Other modules are returned as they are.
pub(super) fn repaired(text: &str) -> String {
    if lists_both_majors(text)
        && let Some(without_old) = remove_entry(text, OLD_KEY)
    {
        return without_old;
    }
    text.to_string()
}

/// The text without the dependency entry of `key`, which has to start its
/// own line.
fn remove_entry(text: &str, key: &str) -> Option<String> {
    let key_at = text.find(key)?;
    let end = entry_end(text, key_at + key.len())?;
    let line_start = text[..key_at].rfind('\n').map_or(0, |at| at + 1);
    if !text[line_start..key_at].trim().is_empty() {
        return None;
    }
    let line_end = text[end..].find('\n').map_or(text.len(), |at| end + at + 1);
    Some(format!("{}{}", &text[..line_start], &text[line_end..]))
}

/// The module file without its dependency on cuenv, so a vendored copy of
/// the schema is the one that is used.
pub(super) fn without_dependency(text: &str) -> String {
    let mut current = text.to_string();
    loop {
        let next = without_first_dependency(&current);
        if next == current {
            return current;
        }
        current = next;
    }
}

fn without_first_dependency(text: &str) -> String {
    const PREFIX: &str = "\"github.com/cuenv/cuenv@v";
    let Some(key_at) = text.find(PREFIX) else {
        return text.to_string();
    };
    let Some(close) = text[key_at + 1..].find('"') else {
        return text.to_string();
    };
    let Some(end) = entry_end(text, key_at + 1 + close + 1) else {
        return text.to_string();
    };
    let line_start = text[..key_at].rfind('\n').map_or(0, |at| at + 1);
    let before = text[line_start..key_at].trim();
    let rest_of_line = text[end..].find('\n').map_or(text.len(), |at| end + at);
    if (before.is_empty() || before == "deps:") && text[end..rest_of_line].trim().is_empty() {
        let line_end = (rest_of_line + 1).min(text.len());
        return format!("{}{}", &text[..line_start], &text[line_end..]);
    }
    format!("{}{}", &text[..key_at], &text[end..])
}

/// Where the value of a dependency ends: the closing brace of `: {...}`, or
/// the end of the line of `: v: "..."`.
fn entry_end(text: &str, from: usize) -> Option<usize> {
    let rest = text[from..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix(':')?;
    let value = rest.trim_start_matches([' ', '\t', '\n']);
    let start = text.len() - value.len();
    if value.starts_with('{') {
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        for (at, ch) in value.char_indices() {
            if in_string {
                match ch {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => in_string = false,
                    _ => {}
                }
                continue;
            }
            match ch {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(start + at + 1);
                    }
                }
                _ => {}
            }
        }
        None
    } else if value.starts_with("v:") {
        Some(start + value.find('\n').unwrap_or(value.len()))
    } else {
        None
    }
}

/// The entry with the string after its first `v:` replaced by the new
/// version.
fn replace_version(entry: &str) -> Option<String> {
    let mut search = 0;
    while let Some(found) = entry[search..].find("v:") {
        let at = search + found;
        let before = entry[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            search = at + 2;
            continue;
        }
        let after = &entry[at + 2..];
        let literal = after.trim_start_matches([' ', '\t']);
        let open = entry.len() - literal.len();
        let body = literal.strip_prefix('"')?;
        let close = body.find('"')?;
        return Some(format!(
            "{}\"{FIRST_VERSION}\"{}",
            &entry[..open],
            &entry[open + 1 + close + 1..]
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_struct_dependency_moves_to_the_first_1_x_version() {
        let text = "module: \"x.y/z\"\ndeps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv: \"v0.94.0\"\n\t}\n}\n";
        let new = update(text).expect("ok").expect("changed");
        assert_eq!(
            new,
            "module: \"x.y/z\"\ndeps: {\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n"
        );
    }

    #[test]
    fn a_one_line_dependency_moves_and_keeps_what_follows() {
        let text =
            "deps: \"github.com/cuenv/cuenv@v0\": v: \"v0.94.0\"\nlanguage: version: \"v0.18.0\"\n";
        let new = update(text).expect("ok").expect("changed");
        assert_eq!(
            new,
            "deps: \"github.com/cuenv/cuenv@v1\": v: \"v1.0.0\"\nlanguage: version: \"v0.18.0\"\n"
        );
    }

    #[test]
    fn other_fields_of_the_dependency_stay() {
        let text = "deps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv:       \"v0.9.0\"\n\t\tdefault: true\n\t}\n}\n";
        let new = update(text).expect("ok").expect("changed");
        assert!(new.contains("v:       \"v1.0.0\""), "{new}");
        assert!(new.contains("default: true"), "{new}");
    }

    #[test]
    fn the_old_entry_goes_when_both_majors_are_listed() {
        let text = "deps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv: \"v0.94.0\"\n\t}\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n";
        let new = update(text).expect("ok").expect("changed");
        assert_eq!(
            new,
            "deps: {\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n"
        );
    }

    #[test]
    fn a_module_on_v1_or_without_cuenv_is_left_alone() {
        assert_eq!(
            update("deps: \"github.com/cuenv/cuenv@v1\": v: \"v1.0.0\"\n"),
            Ok(None)
        );
        assert_eq!(update("module: \"x.y/z\"\n"), Ok(None));
    }

    #[test]
    fn a_dependency_without_a_version_is_reported() {
        assert!(update("deps: \"github.com/cuenv/cuenv@v0\": {default: true}\n").is_err());
    }
}

#[cfg(test)]
mod both_majors_tests {
    use super::*;

    const BOTH: &str = "deps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv: \"v0.94.0\"\n\t}\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n";

    #[test]
    fn a_module_that_lists_both_majors_is_read_with_the_old_one() {
        assert!(lists_both_majors(BOTH));
        assert_eq!(
            old_schema_only(BOTH).as_deref(),
            Some("deps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv: \"v0.94.0\"\n\t}\n}\n")
        );
        assert_eq!(
            repaired(BOTH),
            "deps: {\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n"
        );
    }

    #[test]
    fn one_major_is_neither_read_differently_nor_repaired() {
        let one = "deps: \"github.com/cuenv/cuenv@v0\": v: \"v0.94.0\"\n";
        assert!(!lists_both_majors(one));
        assert_eq!(old_schema_only(one), None);
        assert_eq!(repaired(one), one);
    }

    #[test]
    fn every_cuenv_dependency_goes_from_a_vendored_copy() {
        assert_eq!(without_dependency(BOTH), "deps: {\n}\n");
    }
}
