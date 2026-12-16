use super::hex_byte;

/// Output conventions for the streaming exporter and the stdlib YAML marshal functions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum YamlScalarStyle {
    Export,
    Marshal,
}

/// The `IsKey` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsKey {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Returns whether YAML syntax or an implicitly typed keyword requires quoting.
///
/// The streaming exporter also checks numeric and timestamp spellings lexically.
/// The stdlib caller checks number spellings against its existing scalar parser.
pub fn yaml_needs_quotes(s: &str, is_key: IsKey, style: YamlScalarStyle) -> bool {
    let is_key = matches!(is_key, IsKey::Yes);
    if s.is_empty() {
        return true;
    }
    let bytes = s.as_bytes();
    // At column zero these introduce or terminate a document. Keep ordinary
    // prefixes like "---flag" plain.
    if (s.starts_with("---") || s.starts_with("..."))
        && matches!(bytes.get(3), None | Some(b' ' | b'\t' | b'\r' | b'\n'))
    {
        return true;
    }
    let first = bytes[0];
    let export = style == YamlScalarStyle::Export;
    match style {
        YamlScalarStyle::Export => {
            if s.len() > 512
                || s == "<<"
                || matches!(first, b' ' | b'\t')
                || matches!(bytes[bytes.len() - 1], b' ' | b'\t')
            {
                return true;
            }
        }
        YamlScalarStyle::Marshal => {
            if (is_key && s.len() > 1024)
                || s.starts_with(char::is_whitespace)
                || s.ends_with(char::is_whitespace)
            {
                return true;
            }
        }
    }

    if matches!(
        first,
        b',' | b'['
            | b']'
            | b'{'
            | b'}'
            | b'#'
            | b'&'
            | b'*'
            | b'!'
            | b'|'
            | b'>'
            | b'\''
            | b'"'
            | b'%'
            | b'@'
            | b'`'
    ) || (export && matches!(first, b'?' | b':'))
        || (matches!(first, b'-' | b'?' | b':')
            && (bytes.len() == 1 || matches!(bytes[1], b' ' | b'\t')))
    {
        return true;
    }

    if s.chars()
        .any(|ch| ch.is_control() || (export && matches!(ch, '\u{2028}' | '\u{2029}')))
        || s.ends_with(':')
        || bytes.windows(2).any(|pair| matches!(pair, b": " | b" #"))
        || (is_key && (s.contains(['[', ']', '{', '}', ',']) || (export && s.contains(':'))))
    {
        return true;
    }

    s == "~"
        || TYPED_KEYWORDS.iter().any(|spellings| {
            if export {
                s.eq_ignore_ascii_case(spellings[0])
            } else {
                spellings.contains(&s)
            }
        })
        || (export && looks_like_yaml_number_or_timestamp(s))
}

// The exporter quotes every case variant, while marshal uses YAML keyword spellings.
const TYPED_KEYWORDS: [[&str; 3]; 13] = [
    ["null", "Null", "NULL"],
    ["true", "True", "TRUE"],
    ["false", "False", "FALSE"],
    ["yes", "Yes", "YES"],
    ["no", "No", "NO"],
    ["on", "On", "ON"],
    ["off", "Off", "OFF"],
    ["y", "Y", "Y"],
    ["n", "N", "N"],
    [".inf", ".Inf", ".INF"],
    ["+.inf", "+.Inf", "+.INF"],
    ["-.inf", "-.Inf", "-.INF"],
    [".nan", ".NaN", ".NAN"],
];

fn looks_like_yaml_number_or_timestamp(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }

    // YAML timestamp prefix: YYYY-MM... (4 digits + '-')
    if bytes.len() >= 5 && bytes[0..4].iter().all(u8::is_ascii_digit) && bytes[4] == b'-' {
        return true;
    }

    // Only numbers starting with sign, digit, or '.' can be implicitly typed as YAML int/float.
    let unsigned = match bytes[0] {
        b'+' | b'-' => &s[1..],
        _ => s,
    };
    if unsigned.is_empty() {
        return false;
    }
    let ub = unsigned.as_bytes();

    // Radix integers: 0x..., 0o..., 0b...
    if ub.len() > 2 && ub[0] == b'0' && matches!(ub[1], b'x' | b'X' | b'o' | b'O' | b'b' | b'B') {
        let rest = &ub[2..];
        let valid = match ub[1] {
            b'x' | b'X' => rest.iter().all(|&c| c.is_ascii_hexdigit() || c == b'_'),
            b'o' | b'O' => rest.iter().all(|&c| matches!(c, b'0'..=b'7' | b'_')),
            _ => rest.iter().all(|&c| matches!(c, b'0' | b'1' | b'_')),
        };
        if valid {
            return true;
        }
    }

    // Base-60 sexagesimal (YAML 1.1 compatibility, e.g. "12:30")
    if ub[0].is_ascii_digit()
        && ub.contains(&b':')
        && ub
            .iter()
            .all(|&c| c.is_ascii_digit() || c == b':' || c == b'.' || c == b'_')
    {
        return true;
    }

    // Decimal integer or float (with optional '_' separators)
    if !ub[0].is_ascii_digit() && ub[0] != b'.' {
        return false;
    }

    let mut idx = 0usize;
    let mut has_digits = false;
    while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
        if ub[idx].is_ascii_digit() {
            has_digits = true;
        }
        idx += 1;
    }
    if idx < ub.len() && ub[idx] == b'.' {
        idx += 1;
        while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
            if ub[idx].is_ascii_digit() {
                has_digits = true;
            }
            idx += 1;
        }
    }
    if !has_digits {
        return false;
    }
    if idx < ub.len() && matches!(ub[idx], b'e' | b'E') {
        idx += 1;
        if idx < ub.len() && matches!(ub[idx], b'+' | b'-') {
            idx += 1;
        }
        let mut exp_digits = false;
        while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
            if ub[idx].is_ascii_digit() {
                exp_digits = true;
            }
            idx += 1;
        }
        if !exp_digits {
            return false;
        }
    }
    idx == ub.len()
}

/// Writes a YAML double-quoted scalar directly to the caller's destination.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn write_yaml_quoted<E>(
    s: &str,
    style: YamlScalarStyle,
    mut write: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    let export = style == YamlScalarStyle::Export;
    write("\"")?;
    let mut start = 0;
    for (idx, ch) in s.char_indices() {
        let hex_escape;
        let escape = match ch {
            '"' => r#"\""#,
            '\\' => r"\\",
            '\0' => r"\0",
            '\x07' => r"\a",
            '\x08' => r"\b",
            '\t' => r"\t",
            '\n' => r"\n",
            '\x0b' => r"\v",
            '\x0c' => r"\f",
            '\r' => r"\r",
            '\x1b' => r"\e",
            '\u{0085}' if export => r"\N",
            '\u{2028}' if export => r"\L",
            '\u{2029}' if export => r"\P",
            c if c.is_ascii_control() || (!export && c.is_control()) => {
                // Unicode controls are all in the C0, DEL, and C1 ranges.
                let [hi, lo] = hex_byte(c as u8);
                hex_escape = [b'\\', b'x', hi, lo];
                std::str::from_utf8(&hex_escape).expect("ASCII escape")
            }
            _ => continue,
        };
        if start < idx {
            write(&s[start..idx])?;
        }
        write(escape)?;
        start = idx + ch.len_utf8();
    }
    if start < s.len() {
        write(&s[start..])?;
    }
    write("\"")
}
