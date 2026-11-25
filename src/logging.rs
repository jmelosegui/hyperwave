//! Logging: a size-rotated log file in the data folder, with every line redacted.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tracing_subscriber::{fmt::MakeWriter, layer::SubscriberExt, util::SubscriberInitExt};

use crate::redact::redact;

pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub const KEEP_FILES: usize = 3;

/// A log file that rotates when it grows past `max_bytes`: `name.log` -> `name.log.1` -> `name.log.2`.
pub struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    state: Mutex<Option<(File, u64)>>,
}

impl RotatingFile {
    pub fn new(path: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> Self {
        Self {
            path: path.into(),
            max_bytes,
            keep: keep.max(1),
            state: Mutex::new(None),
        }
    }

    fn rotated(&self, n: usize) -> PathBuf {
        let mut s = self.path.as_os_str().to_owned();
        s.push(format!(".{n}"));
        PathBuf::from(s)
    }

    fn rotate(&self) {
        let last = self.keep - 1;
        if last == 0 {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        let _ = std::fs::remove_file(self.rotated(last));
        for n in (1..last).rev() {
            let _ = std::fs::rename(self.rotated(n), self.rotated(n + 1));
        }
        let _ = std::fs::rename(&self.path, self.rotated(1));
    }

    fn open(&self) -> io::Result<(File, u64)> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok((file, len))
    }

    pub fn write_line(&self, buf: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_none() {
            *state = Some(self.open()?);
        }
        if let Some((_, len)) = state.as_ref()
            && *len + buf.len() as u64 > self.max_bytes
            && *len > 0
        {
            *state = None;
            self.rotate();
            *state = Some(self.open()?);
        }
        let (file, len) = state.as_mut().expect("log file is open");
        file.write_all(buf)?;
        *len += buf.len() as u64;
        Ok(())
    }
}

/// Wraps any `MakeWriter` so each event is buffered and redacted before it is written.
pub struct RedactingMakeWriter<M> {
    inner: M,
}

impl<M> RedactingMakeWriter<M> {
    pub fn new(inner: M) -> Self {
        Self { inner }
    }
}

pub struct RedactingWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    fn flush_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let text = redact(&String::from_utf8_lossy(&self.buf));
        self.buf.clear();
        self.inner.write_all(text.as_bytes())?;
        self.inner.flush()
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_buf();
    }
}

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for RedactingMakeWriter<M> {
    type Writer = RedactingWriter<M::Writer>;
    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.inner.make_writer(),
            buf: Vec::new(),
        }
    }
}

/// `MakeWriter` for a shared [`RotatingFile`].
#[derive(Clone)]
pub struct FileMakeWriter(Arc<RotatingFile>);

pub struct FileWriter(Arc<RotatingFile>);

impl Write for FileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_line(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for FileMakeWriter {
    type Writer = FileWriter;
    fn make_writer(&'a self) -> Self::Writer {
        FileWriter(self.0.clone())
    }
}

/// Sets up logging to `home/<file_name>` (rotated, redacted) and, when `also_stderr`, to stderr.
/// Calling it twice is harmless (the second call is ignored).
pub fn init(home: &Path, file_name: &str, also_stderr: bool) {
    let file = Arc::new(RotatingFile::new(
        home.join(file_name),
        MAX_LOG_BYTES,
        KEEP_FILES,
    ));
    let level = std::env::var("HYPERWAVE_LOG")
        .ok()
        .and_then(|v| v.parse::<tracing::Level>().ok())
        .unwrap_or(tracing::Level::INFO);
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(tracing::Level::WARN)
        .with_target("hyperwave", level);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(RedactingMakeWriter::new(FileMakeWriter(file)));
    let stderr_layer = also_stderr.then(|| {
        tracing_subscriber::fmt::layer().with_writer(RedactingMakeWriter::new(io::stderr))
    });
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_three_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let f = RotatingFile::new(&path, 100, 3);
        for _ in 0..20 {
            f.write_line(&[b'x'; 40]).unwrap();
        }
        assert!(path.exists());
        assert!(dir.path().join("t.log.1").exists());
        assert!(dir.path().join("t.log.2").exists());
        assert!(!dir.path().join("t.log.3").exists());
        assert!(std::fs::metadata(&path).unwrap().len() <= 100);
    }

    #[test]
    fn redacting_writer_redacts() {
        crate::redact::register_secret("very-secret-value-123");
        let mut out = Vec::new();
        {
            let mut w = RedactingWriter {
                inner: &mut out,
                buf: Vec::new(),
            };
            w.write_all(b"a very-secret-value-123 b").unwrap();
        }
        assert_eq!(String::from_utf8(out).unwrap(), "a <secret> b");
    }
}
