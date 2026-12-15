//! Zero-unnecessary-allocation output writer trait and fast buffer adapters.

use std::{fmt, io};

use crate::error::ExportError;

const SPACE_CHUNK: &str = "                                                                ";
const TAB_CHUNK: &str = "\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t";

/// Output sink trait for format encoders, supporting static dispatch (`<W: FormatWriter>`)
/// on hot encoding paths as well as `&mut dyn FormatWriter` at cold CLI boundaries.
pub trait FormatWriter {
    /// Writes a valid UTF-8 string slice.
    ///
    /// # Errors
    ///
    /// Returns an error if write str fails.
    fn write_str(&mut self, s: &str) -> Result<(), ExportError>;

    /// Writes a single ASCII byte.
    ///
    /// # Errors
    ///
    /// Returns an error if write byte fails.
    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        debug_assert!(
            b.is_ascii(),
            "FormatWriter::write_byte expects an ASCII byte"
        );
        let buf = [b];
        self.write_bytes_raw(&buf)
    }

    /// Writes raw UTF-8/ASCII bytes without intermediate conversion where supported.
    ///
    /// # Errors
    ///
    /// Returns an error if write bytes raw fails.
    #[inline]
    fn write_bytes_raw(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        match std::str::from_utf8(bytes) {
            Ok(s) => self.write_str(s),
            Err(e) => Err(ExportError::Io(e.to_string())),
        }
    }

    /// Writes `count` ASCII space characters (`' '`).
    ///
    /// # Errors
    ///
    /// Returns an error if write spaces fails.
    #[inline]
    fn write_spaces(&mut self, count: usize) -> Result<(), ExportError> {
        let mut rem = count;
        while rem >= SPACE_CHUNK.len() {
            self.write_str(SPACE_CHUNK)?;
            rem -= SPACE_CHUNK.len();
        }
        if rem > 0 {
            self.write_str(&SPACE_CHUNK[..rem])?;
        }
        Ok(())
    }

    /// Writes `count` ASCII tab characters (`'\t'`).
    ///
    /// # Errors
    ///
    /// Returns an error if write tabs fails.
    #[inline]
    fn write_tabs(&mut self, count: usize) -> Result<(), ExportError> {
        let mut rem = count;
        while rem >= TAB_CHUNK.len() {
            self.write_str(TAB_CHUNK)?;
            rem -= TAB_CHUNK.len();
        }
        if rem > 0 {
            self.write_str(&TAB_CHUNK[..rem])?;
        }
        Ok(())
    }

    /// Writes formatted arguments without allocating when `as_str()` is available.
    ///
    /// # Errors
    ///
    /// Returns an error if write fmt fails.
    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        if let Some(s) = args.as_str() {
            return self.write_str(s);
        }
        let mut adapter = FmtAdapter {
            inner: self,
            err: None,
        };
        if fmt::Write::write_fmt(&mut adapter, args).is_err() {
            return Err(adapter
                .err
                .unwrap_or_else(|| ExportError::Io("formatting write failed".to_string())));
        }
        Ok(())
    }
}

struct FmtAdapter<'a, W: FormatWriter + ?Sized> {
    inner: &'a mut W,
    err: Option<ExportError>,
}

impl<W: FormatWriter + ?Sized> fmt::Write for FmtAdapter<'_, W> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        match self.inner.write_str(s) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.err = Some(e);
                Err(fmt::Error)
            }
        }
    }
}

impl FormatWriter for Vec<u8> {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        self.extend_from_slice(s.as_bytes());
        Ok(())
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        self.push(b);
        Ok(())
    }

    #[inline]
    fn write_bytes_raw(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.extend_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn write_spaces(&mut self, count: usize) -> Result<(), ExportError> {
        self.resize(self.len() + count, b' ');
        Ok(())
    }

    #[inline]
    fn write_tabs(&mut self, count: usize) -> Result<(), ExportError> {
        self.resize(self.len() + count, b'\t');
        Ok(())
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        io::Write::write_fmt(self, args).map_err(|e| ExportError::Io(e.to_string()))
    }
}

impl FormatWriter for String {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        self.push_str(s);
        Ok(())
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        if b.is_ascii() {
            self.push(b as char);
            Ok(())
        } else {
            Err(ExportError::Io(format!(
                "non-ASCII single byte 0x{b:02x} written to String"
            )))
        }
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        fmt::Write::write_fmt(self, args).map_err(|e| ExportError::Io(e.to_string()))
    }
}

impl<W: FormatWriter + ?Sized> FormatWriter for &mut W {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        (**self).write_str(s)
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        (**self).write_byte(b)
    }

    #[inline]
    fn write_bytes_raw(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        (**self).write_bytes_raw(bytes)
    }

    #[inline]
    fn write_spaces(&mut self, count: usize) -> Result<(), ExportError> {
        (**self).write_spaces(count)
    }

    #[inline]
    fn write_tabs(&mut self, count: usize) -> Result<(), ExportError> {
        (**self).write_tabs(count)
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        (**self).write_fmt(args)
    }
}

/// Adapter wrapping any [`std::fmt::Write`] as a [`FormatWriter`].
#[derive(Debug)]
pub struct FmtFormatWriter<W>(pub W);

impl<W: fmt::Write> FormatWriter for FmtFormatWriter<W> {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        self.0
            .write_str(s)
            .map_err(|e| ExportError::Io(e.to_string()))
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        if b.is_ascii() {
            self.0
                .write_char(b as char)
                .map_err(|e| ExportError::Io(e.to_string()))
        } else {
            Err(ExportError::Io(format!(
                "non-ASCII single byte 0x{b:02x} written to fmt::Write"
            )))
        }
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        self.0
            .write_fmt(args)
            .map_err(|e| ExportError::Io(e.to_string()))
    }
}

/// Adapter wrapping any [`std::io::Write`] as a [`FormatWriter`].
#[derive(Debug)]
pub struct IoFormatWriter<W>(pub W);

impl<W: io::Write> FormatWriter for IoFormatWriter<W> {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        self.0
            .write_all(s.as_bytes())
            .map_err(|e| ExportError::Io(e.to_string()))
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> Result<(), ExportError> {
        self.0
            .write_all(&[b])
            .map_err(|e| ExportError::Io(e.to_string()))
    }

    #[inline]
    fn write_bytes_raw(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.0
            .write_all(bytes)
            .map_err(|e| ExportError::Io(e.to_string()))
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), ExportError> {
        self.0
            .write_fmt(args)
            .map_err(|e| ExportError::Io(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter;

    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl fmt::Write for FailingWriter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    #[test]
    fn format_writer_spaces_tabs_and_errors() {
        let mut v = Vec::new();
        v.write_spaces(70).unwrap();
        v.write_tabs(20).unwrap();
        assert_eq!(v.len(), 90);
        assert!(v[..70].iter().all(|&b| b == b' '));
        assert!(v[70..].iter().all(|&b| b == b'\t'));

        let mut s = String::new();
        s.write_spaces(70).unwrap();
        s.write_tabs(20).unwrap();
        assert_eq!(s.len(), 90);
        assert!(s.write_byte(0xff).is_err());

        let mut io_fail = IoFormatWriter(FailingWriter);
        let err = io_fail.write_str("abc").unwrap_err();
        assert!(matches!(err, ExportError::Io(msg) if msg.contains("broken pipe")));

        let mut fmt_fail = FmtFormatWriter(FailingWriter);
        assert!(fmt_fail.write_fmt(format_args!("x={}", 1)).is_err());
    }
}
