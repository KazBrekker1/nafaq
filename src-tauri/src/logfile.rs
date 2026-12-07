//! Diagnostic log: every tracing line also goes to `<app log dir>/nafaq.log`
//! (rotated to `nafaq.log.1` past `MAX_BYTES`), so a call problem on a phone
//! (where stdout is discarded) can be copied out from Settings.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// How much of the log the Settings "copy" button hands out.
const TAIL_BYTES: u64 = 256 * 1024;

struct LogFile {
    path: PathBuf,
    file: File,
    written: u64,
}

static LOG: Mutex<Option<LogFile>> = Mutex::new(None);

/// Starts mirroring log lines into `dir/nafaq.log`. Lines logged before this
/// (early startup) only reach stdout.
pub fn open(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("nafaq.log");
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let written = file.metadata()?.len();
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(LogFile { path, file, written });
    Ok(())
}

/// The last `TAIL_BYTES` of the log (previous rotation included when the
/// current file is short), or a note when there is none.
pub fn tail() -> String {
    let path = match LOG.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(log) => log.path.clone(),
        None => return "No diagnostic log file is open.".into(),
    };
    let mut out = Vec::new();
    let current_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if current_len < TAIL_BYTES {
        let _ = read_tail(&rotated(&path), TAIL_BYTES - current_len, &mut out);
    }
    let _ = read_tail(&path, TAIL_BYTES, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

fn rotated(path: &Path) -> PathBuf {
    path.with_extension("log.1")
}

fn read_tail(path: &Path, max: u64, out: &mut Vec<u8>) -> io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    file.read_to_end(out)?;
    Ok(())
}

/// `tracing_subscriber` writer: stdout plus the log file when open.
pub struct TeeWriter;

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stdout().write_all(buf);
        let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(log) = guard.as_mut() {
            if log.written + buf.len() as u64 > MAX_BYTES {
                let _ = std::fs::rename(&log.path, rotated(&log.path));
                if let Ok(file) = OpenOptions::new().create(true).append(true).open(&log.path) {
                    log.file = file;
                    log.written = 0;
                }
            }
            if log.file.write_all(buf).is_ok() {
                log.written += buf.len() as u64;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_tails() {
        let dir = std::env::temp_dir().join(format!("nafaq-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        open(&dir).unwrap();
        let line = vec![b'x'; 1023];
        for _ in 0..(MAX_BYTES / 1024 + 10) {
            TeeWriter.write_all(&line).unwrap();
            TeeWriter.write_all(b"\n").unwrap();
        }
        assert!(rotated(&dir.join("nafaq.log")).exists());
        assert!(std::fs::metadata(dir.join("nafaq.log")).unwrap().len() < MAX_BYTES);
        assert_eq!(tail().len() as u64, TAIL_BYTES);
        *LOG.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
