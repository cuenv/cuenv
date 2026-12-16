use super::hex_byte;

/// Controls which characters are escaped by the JSON lexical writer.
#[derive(Clone, Copy)]
pub enum JsonEscaping {
    /// Escape JSON string contents.
    String,
    /// Escape JSON string contents and HTML-sensitive characters.
    StringWithHtml,
    /// Escape HTML-sensitive characters within already-encoded JSON.
    HtmlOnly,
}

const STRING_ESCAPE: u8 = 1;
const HTML_ESCAPE: u8 = 2;
const ESCAPES: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 0x20 {
        table[i] = STRING_ESCAPE;
        i += 1;
    }
    table[b'"' as usize] = STRING_ESCAPE;
    table[b'\\' as usize] = STRING_ESCAPE;
    table[b'<' as usize] = HTML_ESCAPE;
    table[b'>' as usize] = HTML_ESCAPE;
    table[b'&' as usize] = HTML_ESCAPE;
    table[0xe2] = HTML_ESCAPE;
    table
};

/// Writes escaped JSON fragments, copying contiguous unescaped text in bulk.
/// The caller controls quoting and the destination.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn write_json_escaped<E>(
    s: &str,
    escaping: JsonEscaping,
    mut write: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    let mask = match escaping {
        JsonEscaping::String => STRING_ESCAPE,
        JsonEscaping::StringWithHtml => STRING_ESCAPE | HTML_ESCAPE,
        JsonEscaping::HtmlOnly => HTML_ESCAPE,
    };
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if ESCAPES[b as usize] & mask == 0 {
            i += 1;
            continue;
        }

        let hex_escape;
        let (escape, width) = match b {
            b'"' => (r#"\""#, 1),
            b'\\' => (r"\\", 1),
            0x08 => (r"\b", 1),
            0x0c => (r"\f", 1),
            b'\n' => (r"\n", 1),
            b'\r' => (r"\r", 1),
            b'\t' => (r"\t", 1),
            b'<' => (r"\u003c", 1),
            b'>' => (r"\u003e", 1),
            b'&' => (r"\u0026", 1),
            // Valid UTF-8 with lead byte E2 always spans three bytes.
            0xe2 => match &bytes[i + 1..i + 3] {
                [0x80, 0xa8] => (r"\u2028", 3),
                [0x80, 0xa9] => (r"\u2029", 3),
                _ => {
                    i += 3;
                    continue;
                }
            },
            ctrl => {
                let [hi, lo] = hex_byte(ctrl);
                hex_escape = [b'\\', b'u', b'0', b'0', hi, lo];
                (std::str::from_utf8(&hex_escape).expect("ASCII escape"), 1)
            }
        };
        if start < i {
            write(&s[start..i])?;
        }
        write(escape)?;
        i += width;
        start = i;
    }
    if start < s.len() {
        write(&s[start..])?;
    }
    Ok(())
}
