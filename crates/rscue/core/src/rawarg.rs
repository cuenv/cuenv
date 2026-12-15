//! Carries raw OS argument bytes through interfaces that require `str`.
//!
//! Like surrogateescape, each invalid byte is represented by a Unicode scalar.
//! The scalar is U+10FF00 plus the byte, preceded by NUL. OS arguments and paths
//! cannot contain NUL, so genuine private-use characters round-trip unchanged.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::Path;

const BASE: u32 = 0x0010_ff00;

/// Copies valid UTF-8 and escapes each invalid byte individually.
#[must_use]
#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn decode(arg: &OsStr) -> Cow<'_, str> {
    if let Some(text) = arg.to_str() {
        return Cow::Borrowed(text);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;

        let mut text = String::with_capacity(arg.len());
        for chunk in arg.as_bytes().utf8_chunks() {
            text.push_str(chunk.valid());
            for &byte in chunk.invalid() {
                text.push('\0');
                text.push(char::from_u32(BASE + u32::from(byte)).unwrap());
            }
        }
        Cow::Owned(text)
    }
    #[cfg(not(unix))]
    arg.to_string_lossy()
}

/// Decodes a private-use marker following the NUL introducer.
#[must_use]
pub fn escaped_byte(marker: char) -> Option<u8> {
    let value = u32::from(marker);
    (BASE + 0x80..=BASE + 0xff)
        .contains(&value)
        .then(|| u8::try_from(value - BASE).unwrap_or(u8::MAX))
}

/// Decodes an escape at the start of `text` and returns the remaining text.
#[must_use]
pub fn take_escaped_byte(text: &str) -> Option<(u8, &str)> {
    let mut chars = text.strip_prefix('\0')?.chars();
    let byte = escaped_byte(chars.next()?)?;
    Some((byte, chars.as_str()))
}

/// Returns the encoded offset of the first invalid byte.
#[must_use]
pub fn first_escaped_byte(text: &str) -> Option<usize> {
    text.match_indices('\0')
        .find_map(|(offset, _)| take_escaped_byte(&text[offset..]).map(|_| offset))
}

#[must_use]
/// Returns whether escaped bytes holds.
pub fn has_escaped_bytes(text: &str) -> bool {
    first_escaped_byte(text).is_some()
}

/// Restores escaped bytes, borrowing when the text contains no escapes.
#[must_use]
#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn to_bytes(text: &str) -> Cow<'_, [u8]> {
    let Some(first) = first_escaped_byte(text) else {
        return Cow::Borrowed(text.as_bytes());
    };
    let mut bytes = Vec::with_capacity(text.len());
    bytes.extend_from_slice(&text.as_bytes()[..first]);
    let mut tail = &text[first..];
    while let Some(offset) = first_escaped_byte(tail) {
        bytes.extend_from_slice(&tail.as_bytes()[..offset]);
        let (byte, rest) = take_escaped_byte(&tail[offset..]).unwrap();
        bytes.push(byte);
        tail = rest;
    }
    bytes.extend_from_slice(tail.as_bytes());
    Cow::Owned(bytes)
}

#[must_use]
/// Converts to os string.
pub fn to_os_string(text: &str) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(to_bytes(text).into_owned())
    }
    #[cfg(not(unix))]
    OsString::from(text)
}

/// Views an argument as a filesystem path with its original bytes.
#[must_use]
pub fn path(text: &str) -> Cow<'_, Path> {
    if has_escaped_bytes(text) {
        Cow::Owned(to_os_string(text).into())
    } else {
        Cow::Borrowed(Path::new(text))
    }
}

/// Replaces each invalid byte with U+FFFD.
#[must_use]
pub fn lossy(text: &str) -> Cow<'_, str> {
    replace(text, CollapseRuns::No)
}

/// Replaces each run of invalid bytes with one U+FFFD, as Go's `strings.ToValidUTF8` does.
#[must_use]
pub fn to_valid_utf8(text: &str) -> Cow<'_, str> {
    replace(text, CollapseRuns::Yes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollapseRuns {
    Yes,
    No,
}

#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn replace(text: &str, collapse_runs: CollapseRuns) -> Cow<'_, str> {
    let collapse_runs = matches!(collapse_runs, CollapseRuns::Yes);
    let Some(first) = first_escaped_byte(text) else {
        return Cow::Borrowed(text);
    };
    let mut valid = String::with_capacity(text.len());
    valid.push_str(&text[..first]);
    let mut tail = &text[first..];
    while let Some(offset) = first_escaped_byte(tail) {
        valid.push_str(&tail[..offset]);
        valid.push('\u{fffd}');
        tail = take_escaped_byte(&tail[offset..]).unwrap().1;
        if collapse_runs {
            while let Some((_, rest)) = take_escaped_byte(tail) {
                tail = rest;
            }
        }
    }
    valid.push_str(tail);
    Cow::Owned(valid)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt as _;

    #[test]
    fn invalid_bytes_round_trip_and_can_be_replaced() {
        let raw = OsStr::from_bytes(b"\xc3\xa9\xff\x80a\xe2\x82");
        let text = decode(raw);
        assert_eq!(first_escaped_byte(&text), Some(2));
        assert_eq!(to_bytes(&text).as_ref(), raw.as_bytes());
        assert_eq!(to_os_string(&text), raw);
        assert_eq!(lossy(&text), "é��a��");
        assert_eq!(to_valid_utf8(&text), "é�a�");
    }

    #[test]
    fn valid_text_is_borrowed_including_private_use_characters() {
        let raw = "hello é\u{10ffff}";
        assert!(matches!(decode(OsStr::new(raw)), Cow::Borrowed(_)));
        assert!(matches!(lossy(raw), Cow::Borrowed(_)));
        assert!(matches!(to_valid_utf8(raw), Cow::Borrowed(_)));
        assert_eq!(to_bytes(raw), raw.as_bytes());
    }
}
