//! Output sink implementations (`StdoutSink`, `StderrSink`, `FileSink`, `BufferSink`).

use std::fs::File;
use std::io::{self, BufWriter, Stderr, Stdout, Write};
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::traits::OutputSink;

/// Buffered [`OutputSink`] writing to standard output.
#[derive(Debug)]
pub struct StdoutSink {
    writer: BufWriter<Stdout>,
}

impl StdoutSink {
    /// Creates a new [`StdoutSink`].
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

impl OutputSink for StdoutSink {
    fn write_str(&mut self, s: &str) -> Result<(), CliError> {
        self.writer.write_all(s.as_bytes())?;
        Ok(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError> {
        self.writer.write_all(bytes)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), CliError> {
        self.writer.flush()?;
        Ok(())
    }
}

/// Buffered [`OutputSink`] writing to standard error.
#[derive(Debug)]
pub struct StderrSink {
    writer: BufWriter<Stderr>,
}

impl StderrSink {
    /// Creates a new [`StderrSink`].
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

impl OutputSink for StderrSink {
    fn write_str(&mut self, s: &str) -> Result<(), CliError> {
        self.writer.write_all(s.as_bytes())?;
        Ok(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError> {
        self.writer.write_all(bytes)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), CliError> {
        self.writer.flush()?;
        Ok(())
    }
}

/// Buffered [`OutputSink`] writing to a file on disk.
#[derive(Debug)]
pub struct FileSink {
    path: PathBuf,
    writer: BufWriter<File>,
}

impl FileSink {
    /// Creates or truncates the file at `path` for buffered writing.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, CliError> {
        let p = path.as_ref().to_path_buf();
        let file = File::create(&p)?;
        Ok(Self {
            path: p,
            writer: BufWriter::new(file),
        })
    }

    /// Returns the destination file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl OutputSink for FileSink {
    fn write_str(&mut self, s: &str) -> Result<(), CliError> {
        self.writer.write_all(s.as_bytes())?;
        Ok(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError> {
        self.writer.write_all(bytes)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), CliError> {
        self.writer.flush()?;
        Ok(())
    }
}

/// In-memory [`OutputSink`] capturing output bytes for buffering and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BufferSink {
    buf: Vec<u8>,
}

impl BufferSink {
    /// Creates an empty [`BufferSink`].
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Creates an empty [`BufferSink`] with preallocated capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    /// Returns captured bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Returns captured text as lossy UTF-8 string.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }

    /// Converts captured bytes to a `String`, returning an error on invalid UTF-8.
    pub fn into_string(self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.buf)
    }

    /// Consumes the sink and returns the underlying byte vector.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Clears captured contents.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Returns `true` if no bytes have been written.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Returns the number of captured bytes.
    pub fn len(&self) -> usize {
        self.buf.len()
    }
}

impl OutputSink for BufferSink {
    fn write_str(&mut self, s: &str) -> Result<(), CliError> {
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError> {
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), CliError> {
        Ok(())
    }
}

/// Resolves `-o/--outfile` (`None` or `"-"` -> `stdout`, otherwise `FileSink`).
pub fn write_to_outfile(
    work_dir: &Path,
    outfile: Option<&Path>,
    default_stdout: &mut dyn OutputSink,
    contents: &[u8],
) -> Result<(), CliError> {
    match outfile {
        None => {
            default_stdout.write_bytes(contents)?;
            default_stdout.flush()
        }
        Some(path) if path == Path::new("-") => {
            default_stdout.write_bytes(contents)?;
            default_stdout.flush()
        }
        Some(path) => {
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                work_dir.join(path)
            };
            let mut file_sink = FileSink::create(resolved)?;
            file_sink.write_bytes(contents)?;
            file_sink.flush()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::SinkFormatWriter;
    use rescue_export::FormatWriter;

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
        let tmp = std::env::temp_dir().join(format!(
            "rescue_cli_output_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let out_file = tmp.join("out.json");
        let mut stdout = BufferSink::new();

        // `-` routes to default_stdout
        write_to_outfile(&tmp, Some(Path::new("-")), &mut stdout, b"via-stdout\n").unwrap();
        assert_eq!(stdout.to_string_lossy(), "via-stdout\n");
        assert!(!out_file.exists());

        // Relative path routes to FileSink under work_dir
        write_to_outfile(&tmp, Some(Path::new("out.json")), &mut stdout, b"{\"ok\":true}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "{\"ok\":true}\n");

        // Direct FileSink usage
        let direct_path = tmp.join("direct.txt");
        let mut fsink = FileSink::create(&direct_path).unwrap();
        assert_eq!(fsink.path(), direct_path);
        fsink.write_str("line1\n").unwrap();
        fsink.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&direct_path).unwrap(), "line1\n");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
