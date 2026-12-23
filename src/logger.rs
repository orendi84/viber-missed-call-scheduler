//! `asctime - name - LEVEL - message` logging to stderr and an optional rotating file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 10 * 1024 * 1024;
const BACKUP_COUNT: u32 = 5;

pub struct Logger {
    name: &'static str,
    file: Option<PathBuf>,
}

impl Logger {
    pub fn new(name: &'static str, file: Option<PathBuf>) -> Self {
        Logger { name, file }
    }

    pub fn info(&self, message: &str) {
        self.log("INFO", message);
    }

    pub fn warning(&self, message: &str) {
        self.log("WARNING", message);
    }

    pub fn error(&self, message: &str) {
        self.log("ERROR", message);
    }

    fn log(&self, level: &str, message: &str) {
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        let line = format!("{time} - {} - {level} - {message}\n", self.name);
        eprint!("{line}");
        if let Some(path) = &self.file
            && let Err(e) = append(path, &line, MAX_BYTES)
        {
            eprintln!("Logging error: {e}");
        }
    }
}

fn backup(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn append(path: &Path, line: &str, max_bytes: u64) -> std::io::Result<()> {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > 0 && size + line.len() as u64 >= max_bytes {
        for n in (1..BACKUP_COUNT).rev() {
            if backup(path, n).exists() {
                fs::rename(backup(path, n), backup(path, n + 1))?;
            }
        }
        fs::rename(path, backup(path, 1))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_five_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        for i in 0..10 {
            append(&path, &format!("line{i}\n"), 8).unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "line9\n");
        assert_eq!(fs::read_to_string(backup(&path, 1)).unwrap(), "line8\n");
        assert!(backup(&path, 5).exists());
        assert!(!backup(&path, 6).exists());
    }
}
