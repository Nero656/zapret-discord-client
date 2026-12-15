use crate::{
    config::read_bounded,
    error::{At, Result},
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tracing_subscriber::fmt::MakeWriter;

const LOG_LIMIT: u64 = 512 * 1024;
const MEMORY_LIMIT: usize = 300;

#[derive(Clone)]
pub struct Logs {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    directory: PathBuf,
    file: File,
    bytes: u64,
    retain: usize,
    level: String,
    recent: VecDeque<String>,
}

impl Logs {
    pub fn new(directory: &Path, retain: usize, level: &str) -> Result<Self> {
        let path = directory.join("manager.jsonl");
        let recent = read_bounded(&path, LOG_LIMIT)
            .ok()
            .map(|bytes| {
                let text = String::from_utf8_lossy(&bytes);
                let mut lines: VecDeque<_> = text
                    .lines()
                    .rev()
                    .take(MEMORY_LIMIT)
                    .map(str::to_owned)
                    .collect();
                lines.make_contiguous().reverse();
                lines
            })
            .unwrap_or_default();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .at("Open log", &path)?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner {
                directory: directory.into(),
                file,
                bytes,
                retain,
                level: level.into(),
                recent,
            })),
        })
    }

    pub fn configure(&self, retain: usize, level: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.retain = retain;
            inner.level = level.into();
        }
    }

    pub fn recent(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|inner| inner.recent.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.recent.clear();
        }
    }
}

pub struct EventWriter {
    inner: Arc<Mutex<Inner>>,
    message: Vec<u8>,
}

impl Write for EventWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.message.len() + data.len() < 64 * 1024 {
            self.message.extend_from_slice(data);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            emit(&mut inner, &self.message);
        }
    }
}

fn emit(inner: &mut Inner, data: &[u8]) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    let Some(level) = value.get("level").and_then(|value| value.as_str()) else {
        return;
    };
    let rank = |level| {
        ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"]
            .iter()
            .position(|value| *value == level)
    };
    if rank(level) < rank(&inner.level) {
        return;
    }
    if inner.bytes + data.len() as u64 > LOG_LIMIT && rotate(inner).is_err() {
        return;
    }
    if inner.file.write_all(data).is_ok() {
        inner.bytes += data.len() as u64;
        if inner.recent.len() >= MEMORY_LIMIT {
            inner.recent.pop_front();
        }
        inner
            .recent
            .push_back(String::from_utf8_lossy(data).trim().to_owned());
    }
}

fn rotate(inner: &mut Inner) -> io::Result<()> {
    let directory = &inner.directory;
    let path = directory.join("manager.jsonl");
    // Close the active handle before a Windows rename. Writing is serialized.
    inner.file = tempfile::tempfile_in(directory)?;
    for number in (1..=30).rev() {
        let file = directory.join(format!("manager.{number}.jsonl"));
        if number >= inner.retain {
            if file.is_file() {
                fs::remove_file(file)?;
            }
        } else if file.is_file() {
            fs::rename(
                file,
                directory.join(format!("manager.{}.jsonl", number + 1)),
            )?;
        }
    }
    if inner.retain > 1 {
        fs::rename(&path, directory.join("manager.1.jsonl"))?;
    } else {
        fs::remove_file(&path)?;
    }
    inner.file = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(path)?;
    inner.bytes = 0;
    Ok(())
}

impl<'a> MakeWriter<'a> for Logs {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter {
            inner: self.inner.clone(),
            message: Vec::new(),
        }
    }
}
