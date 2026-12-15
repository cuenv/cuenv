#[derive(Clone, Copy)]
pub struct ByteCursor<'a> {
    pub(super) src: &'a str,
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
}

pub enum EscapeError<'a> {
    Unterminated,
    Unknown(u8),
    ShortHex,
    InvalidHex(&'a str),
    InvalidScalar(u32),
    InvalidOctal,
}

/// The `Separators` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Separators {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl<'a> ByteCursor<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        let bom = '\u{FEFF}';
        Self {
            src,
            bytes: src.as_bytes(),
            pos: if src.starts_with(bom) {
                bom.len_utf8()
            } else {
                0
            },
        }
    }

    pub(super) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    pub(super) fn skip_trivia(&mut self, separators: Separators) {
        let separators = matches!(separators, Separators::Yes);
        while let Some(byte) = self.peek() {
            if byte.is_ascii_whitespace() || (separators && matches!(byte, b',' | b';')) {
                self.pos += 1;
            } else if self.bytes.get(self.pos..self.pos + 2) == Some(b"//") {
                self.skip_line_comment();
            } else {
                break;
            }
        }
    }

    pub(super) fn skip_line_comment(&mut self) {
        self.pos += 2;
        while let Some(byte) = self.peek() {
            self.pos += 1;
            if byte == b'\n' {
                break;
            }
        }
    }

    pub(super) fn count_hashes(&self, start: usize) -> usize {
        self.bytes[start..]
            .iter()
            .take_while(|&&b| b == b'#')
            .count()
    }

    pub(super) fn take_hashes(&mut self) -> usize {
        let hashes = self.count_hashes(self.pos);
        self.pos += hashes;
        hashes
    }

    pub(super) fn take_delimiter(&mut self, quote: u8, quotes: usize, hashes: usize) -> bool {
        if !(0..quotes).all(|i| self.bytes.get(self.pos + i) == Some(&quote))
            || !(0..hashes).all(|i| self.bytes.get(self.pos + quotes + i) == Some(&b'#'))
        {
            return false;
        }
        self.pos += quotes + hashes;
        true
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub(super) fn read_escape(&mut self) -> Result<char, EscapeError<'a>> {
        let esc = self.peek().ok_or(EscapeError::Unterminated)?;
        self.pos += 1;
        let ch = match esc {
            b'a' => '\x07',
            b'b' => '\x08',
            b'f' => '\x0c',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'v' => '\x0b',
            b'\\' | b'/' | b'"' | b'\'' => char::from(esc),
            b'x' => return self.read_hex(2),
            b'u' => return self.read_hex(4),
            b'U' => return self.read_hex(8),
            b'0'..=b'7' => {
                let mut value = u32::from(esc - b'0');
                for _ in 0..2 {
                    let Some(digit @ b'0'..=b'7') = self.peek() else {
                        return Err(EscapeError::InvalidOctal);
                    };
                    value = (value << 3) | u32::from(digit - b'0');
                    self.pos += 1;
                }
                char::from_u32(value).expect("three octal digits form a Unicode scalar")
            }
            _ => return Err(EscapeError::Unknown(esc)),
        };
        Ok(ch)
    }

    fn read_hex(&mut self, digits: usize) -> Result<char, EscapeError<'a>> {
        let end = self.pos + digits;
        let input = self.src.get(self.pos..end).ok_or(EscapeError::ShortHex)?;
        let value = u32::from_str_radix(input, 16).map_err(|_| EscapeError::InvalidHex(input))?;
        self.pos = end;
        char::from_u32(value).ok_or(EscapeError::InvalidScalar(value))
    }
}
