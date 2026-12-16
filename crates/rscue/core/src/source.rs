use std::borrow::Cow;

const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// Decodes a source file as UTF-8 or BOM-marked UTF-16, replacing malformed input with U+FFFD.
/// A leading BOM is consumed. Valid UTF-8 is borrowed from the input.
#[must_use]
pub fn decode_source(bytes: &[u8]) -> Cow<'_, str> {
    let from_bytes = match bytes {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => return String::from_utf8_lossy(bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes)),
    };
    let (chunks, remainder) = bytes[2..].as_chunks::<2>();
    let trailing = (!remainder.is_empty()).then_some(0xfffd);
    let mut units = chunks
        .iter()
        .copied()
        .map(from_bytes)
        .chain(trailing)
        .peekable();
    Cow::Owned(
        std::iter::from_fn(|| {
            let unit = units.next()?;
            // Go consumes a low surrogate after any surrogate, including another low surrogate.
            let rune = if (0xd800..=0xdfff).contains(&unit)
                && let Some(low) = units.next_if(|next| (0xdc00..=0xdfff).contains(next))
            {
                char::decode_utf16([unit, low]).next().and_then(Result::ok)
            } else {
                char::from_u32(u32::from(unit))
            };
            Some(rune.unwrap_or(char::REPLACEMENT_CHARACTER))
        })
        .collect(),
    )
}

pub fn decode_owned_source(bytes: Vec<u8>) -> String {
    if bytes.starts_with(UTF8_BOM) {
        return decode_source(&bytes).into_owned();
    }
    // UTF-16 BOMs fail UTF-8 validation too. Plain UTF-8 keeps its original allocation.
    String::from_utf8(bytes).unwrap_or_else(|error| decode_source(error.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_utf8_is_borrowed() {
        let input = "héllo";
        assert!(matches!(decode_source(input.as_bytes()), Cow::Borrowed(text) if text == input));
    }

    #[test]
    fn owned_plain_utf8_reuses_the_input_allocation() {
        let input = "héllo".as_bytes().to_vec();
        let original = input.as_ptr();
        let decoded = decode_owned_source(input);
        assert_eq!(decoded, "héllo");
        assert_eq!(decoded.as_ptr(), original);
    }

    #[test]
    fn strips_utf8_bom() {
        assert_eq!(decode_source(b"\xef\xbb\xbfhello"), "hello");
    }

    #[test]
    fn decodes_utf16_in_both_byte_orders() {
        assert_eq!(decode_source(b"\xff\xfe\xe9\x00\x3d\xd8\x00\xde"), "é😀");
        assert_eq!(decode_source(b"\xfe\xff\x00\xe9\xd8\x3d\xde\x00"), "é😀");
    }

    #[test]
    fn replaces_unpaired_utf16_surrogates() {
        assert_eq!(decode_source(b"\xff\xfe\x00\xd8a\x00\x00\xdc"), "�a�");
    }

    #[test]
    fn consumes_two_adjacent_low_surrogates_as_one_replacement() {
        assert_eq!(
            decode_source(b"\xff\xfe\x3d\xd8\x00\xde\x00\xdc\x01\xdc"),
            "😀�"
        );
    }

    #[test]
    fn replaces_a_trailing_odd_utf16_byte() {
        assert_eq!(decode_source(b"\xfe\xff\x00a\x00"), "a�");
    }

    #[test]
    fn replaces_invalid_utf8_sequences() {
        assert_eq!(decode_source(b"a\xffb\xe2\x82"), "a�b�");
    }
}
