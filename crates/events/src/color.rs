//! Colour of the output of child processes that cuenv captures.
//!
//! A child whose stdout is a pipe drops its colour, so cuenv asks for colour
//! when its own output is a terminal, and removes colour codes again when its
//! own output is redirected, so that a log or a pipe never holds raw escapes.

use std::borrow::Cow;

/// Where the colour of a child's output ends up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorOutput {
    /// cuenv's own output is a terminal, so a child's colour is shown.
    Terminal,
    /// cuenv's output is redirected, or `NO_COLOR` is set. Colour codes would
    /// corrupt what a child prints as data, such as `gh api` writing JSON.
    Plain,
}

impl ColorOutput {
    /// Decide from cuenv's own streams and the host's `NO_COLOR`.
    #[must_use]
    pub fn detect() -> Self {
        use std::io::IsTerminal;
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        if !no_color && (std::io::stdout().is_terminal() || std::io::stderr().is_terminal()) {
            Self::Terminal
        } else {
            Self::Plain
        }
    }
}

/// Variables that make a child colour its output even though cuenv captures it.
///
/// Empty unless `output` is a terminal, and never replaces a variable the
/// task or the caller already set (`is_set`).
#[must_use]
pub fn forced_color_vars(
    output: ColorOutput,
    is_set: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    match output {
        ColorOutput::Plain => Vec::new(),
        ColorOutput::Terminal => ["FORCE_COLOR", "CLICOLOR_FORCE"]
            .into_iter()
            .filter(|name| !is_set(name))
            .map(|name| (name, "1"))
            .collect(),
    }
}

/// Remove colour and style codes (CSI `SGR` sequences, `ESC [ … m`) from a
/// line, leaving every other character, escape sequence and tab untouched.
///
/// Borrows the line when it holds no such code, which is the common case.
#[must_use]
pub fn strip_color_codes(line: &str) -> Cow<'_, str> {
    if !line.contains('\u{1b}') {
        return Cow::Borrowed(line);
    }
    let mut plain = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("\u{1b}[") {
        let after = &rest[start + 2..];
        // Parameters are digits and `;` or `:`; `m` ends a colour sequence.
        let parameters = after
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
            .count();
        if after.as_bytes().get(parameters) == Some(&b'm') {
            plain.push_str(&rest[..start]);
            rest = &after[parameters + 1..];
        } else {
            // Some other sequence: keep it, and look after its introducer.
            plain.push_str(&rest[..start + 2]);
            rest = after;
        }
    }
    plain.push_str(rest);
    Cow::Owned(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_color_vars_follow_the_terminal() {
        assert_eq!(forced_color_vars(ColorOutput::Plain, |_| false), Vec::new());
        assert_eq!(
            forced_color_vars(ColorOutput::Terminal, |_| false),
            vec![("FORCE_COLOR", "1"), ("CLICOLOR_FORCE", "1")]
        );
    }

    #[test]
    fn forced_color_vars_keep_what_is_already_set() {
        assert_eq!(
            forced_color_vars(ColorOutput::Terminal, |name| name == "FORCE_COLOR"),
            vec![("CLICOLOR_FORCE", "1")]
        );
    }

    #[test]
    fn strip_color_codes_borrows_a_plain_line() {
        assert!(matches!(
            strip_color_codes("ready\ton :8080"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn strip_color_codes_removes_style_and_colour() {
        assert_eq!(
            strip_color_codes(
                "\u{1b}[1;32mINFO\u{1b}[0m listening \u{1b}[38;2;1;2;3mon\u{1b}[m :80"
            ),
            "INFO listening on :80"
        );
        assert_eq!(strip_color_codes("\u{1b}[38:5:208mx\u{1b}[0m"), "x");
    }

    #[test]
    fn strip_color_codes_keeps_other_sequences() {
        assert_eq!(strip_color_codes("a\u{1b}[2Kb\u{1b}[31mc"), "a\u{1b}[2Kbc");
        assert_eq!(
            strip_color_codes("trailing \u{1b}[31"),
            "trailing \u{1b}[31"
        );
        assert_eq!(
            strip_color_codes("lone \u{1b} escape"),
            "lone \u{1b} escape"
        );
    }
}
