//! Output sink implementations (`StdoutSink`, `StderrSink`, `FileSink`, `BufferSink`).

use std::fs::File;
use std::io::{self, BufWriter, Stderr, Stdout, Write};
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::traits::OutputSink;

// The named sinks are part of the CLI library API. They all delegate to std::io::Write.
macro_rules! impl_writer_sink {
    ($sink:ty, $writer:ident) => {
        impl OutputSink for $sink {
            fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError> {
                self.$writer.write_all(bytes)?;
                Ok(())
            }

            fn flush(&mut self) -> Result<(), CliError> {
                Write::flush(&mut self.$writer)?;
                Ok(())
            }
        }
    };
}

/// Buffered [`OutputSink`] writing to standard output.
#[derive(Debug)]
pub struct StdoutSink {
    writer: BufWriter<Stdout>,
}

impl StdoutSink {
    /// Creates a new [`StdoutSink`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            writer: BufWriter::new(io::stdout()),
        }
    }
}

impl Default for StdoutSink {
    fn default() -> Self {
        Self::new()
    }
}

impl_writer_sink!(StdoutSink, writer);

/// Buffered [`OutputSink`] writing to standard error.
#[derive(Debug)]
pub struct StderrSink {
    writer: BufWriter<Stderr>,
}

impl StderrSink {
    /// Creates a new [`StderrSink`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            writer: BufWriter::new(io::stderr()),
        }
    }
}

impl Default for StderrSink {
    fn default() -> Self {
        Self::new()
    }
}

impl_writer_sink!(StderrSink, writer);

/// Buffered [`OutputSink`] writing to a file on disk.
#[derive(Debug)]
pub struct FileSink {
    path: PathBuf,
    writer: BufWriter<File>,
}

impl FileSink {
    /// Creates or truncates the file at `path` for buffered writing.
    ///
    /// # Errors
    ///
    /// Returns an error if create fails.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, CliError> {
        let p = path.as_ref().to_path_buf();
        let file = File::create(&p)?;
        Ok(Self {
            path: p,
            writer: BufWriter::new(file),
        })
    }

    /// Returns the destination file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl_writer_sink!(FileSink, writer);

/// In-memory [`OutputSink`] capturing output bytes for buffering and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BufferSink {
    buf: Vec<u8>,
}

impl BufferSink {
    /// Creates an empty [`BufferSink`].
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Creates an empty [`BufferSink`] with preallocated capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    /// Returns captured bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Returns captured text as lossy UTF-8 string.
    #[must_use]
    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }

    /// Converts captured bytes to a `String`, returning an error on invalid UTF-8.
    ///
    /// # Errors
    ///
    /// Returns an error if into string fails.
    pub fn into_string(self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.buf)
    }

    /// Consumes the sink and returns the underlying byte vector.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Clears captured contents.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Returns `true` if no bytes have been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Returns the number of captured bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }
}

impl_writer_sink!(BufferSink, buf);

/// Arguments for [`write_to_outfile`].
pub struct WriteToOutfileArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `work_dir` argument.
    pub work_dir: &'a0 Path,
    /// The `outfile` argument.
    pub outfile: Option<&'a1 Path>,
    /// The `default_stdout` argument.
    pub default_stdout: &'a2 mut dyn OutputSink,
    /// The `contents` argument.
    pub contents: &'a3 [u8],
}

/// Writes a complete output buffer to stdout or to a file and flushes the destination.
///
/// # Errors
///
/// Returns an error if write to outfile fails.
pub fn write_to_outfile(
    WriteToOutfileArgs {
        work_dir,
        outfile,
        default_stdout,
        contents,
    }: WriteToOutfileArgs<'_, '_, '_, '_>,
) -> Result<(), CliError> {
    let Some(path) = outfile.filter(|path| *path != Path::new("-")) else {
        default_stdout.write_bytes(contents)?;
        return default_stdout.flush();
    };
    let mut file = BufWriter::new(File::create(work_dir.join(path))?);
    file.write_all(contents)?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::SinkFormatWriter;
    use rscue_export::FormatWriter;

    #[test]
    fn buffer_sink_and_format_writer_bridge() {
        let mut sink = BufferSink::new();
        assert!(sink.is_empty());

        sink.write_str("hello ").unwrap();
        sink.write_bytes(b"world").unwrap();
        sink.flush().unwrap();
        assert_eq!(sink.len(), 11);
        assert_eq!(sink.as_bytes(), b"hello world");

        {
            let mut fw = SinkFormatWriter(&mut sink);
            fw.write_str("!").unwrap();
            fw.write_byte(b'\n').unwrap();
        }
        assert_eq!(sink.into_string().unwrap(), "hello world!\n");
    }

    #[test]
    fn file_sink_and_outfile_dash_routing() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();

        let out_file = tmp.join("out.json");
        let mut stdout = BufferSink::new();

        // `-` routes to default_stdout
        write_to_outfile(WriteToOutfileArgs {
            work_dir: tmp,
            outfile: Some(Path::new("-")),
            default_stdout: &mut stdout,
            contents: b"via-stdout\n",
        })
        .unwrap();
        assert_eq!(stdout.to_string_lossy(), "via-stdout\n");
        assert!(!out_file.exists());

        // Relative path routes to FileSink under work_dir
        write_to_outfile(WriteToOutfileArgs {
            work_dir: tmp,
            outfile: Some(Path::new("out.json")),
            default_stdout: &mut stdout,
            contents: b"{\"ok\":true}\n",
        })
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&out_file).unwrap(),
            "{\"ok\":true}\n"
        );

        // Direct FileSink usage
        let direct_path = tmp.join("direct.txt");
        let mut fsink = FileSink::create(&direct_path).unwrap();
        assert_eq!(fsink.path(), direct_path);
        fsink.write_str("line1\n").unwrap();
        fsink.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&direct_path).unwrap(), "line1\n");
    }
}
