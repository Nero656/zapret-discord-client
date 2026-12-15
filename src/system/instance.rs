use crate::{
    config::read_bounded,
    error::{At, Result},
    system::native::{Handle, wide},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

pub enum Instance {
    Primary(Primary),
    Forwarded,
}

pub struct Primary {
    _lock: File,
    event: Handle,
    inbox: PathBuf,
}

pub enum Launch {
    Show,
    Zip(PathBuf),
}

pub fn acquire(root: &Path, zip: Option<&Path>) -> Result<Instance> {
    let inbox = root.join("staging/launch");
    fs::create_dir_all(&inbox).at("Create launch inbox", &inbox)?;
    let scope = fs::canonicalize(root).unwrap_or_else(|_| root.into());
    let digest = Sha256::digest(scope.to_string_lossy().to_uppercase().as_bytes());
    let name = format!(
        "Local\\ZapretManager-{}",
        crate::updater::archive::hex(&digest)
    );
    let event = Handle::from_raw(unsafe { CreateEventW(ptr::null(), 0, 0, wide(name).as_ptr()) })?;
    let lock = root.join("config/manager.lock");
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
    {
        Ok(file) => Ok(Instance::Primary(Primary {
            _lock: file,
            event,
            inbox,
        })),
        Err(error) if error.raw_os_error() == Some(32) => {
            let mut message = tempfile::Builder::new()
                .prefix("launch-")
                .tempfile_in(&inbox)?;
            let contents = zip
                .filter(|path| path.is_absolute())
                .and_then(Path::to_str)
                .and_then(|path| serde_json::to_string(path).ok())
                .unwrap_or("null".into());
            message.write_all(contents.as_bytes())?;
            let output = message.path().with_extension("json");
            message
                .persist_noclobber(output)
                .map_err(|error| error.error)?;
            if unsafe { SetEvent(event.raw()) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Instance::Forwarded)
        }
        Err(error) => Err(error).at("Acquire manager lock", &lock),
    }
}

impl Primary {
    pub fn pending(&self, timeout_ms: u32) -> Result<Vec<Launch>> {
        if !self.event.wait_ms(timeout_ms)? {
            return Ok(Vec::new());
        }
        let mut launches = Vec::new();
        for item in fs::read_dir(&self.inbox)?.take(100) {
            let path = item?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json")
                || !path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .starts_with("launch-")
                || crate::core::distribution::ordinary(&path, false).is_err()
            {
                continue;
            }
            let payload = read_bounded(&path, 64 * 1024)
                .ok()
                .and_then(|data| serde_json::from_slice::<Option<PathBuf>>(&data).ok())
                .flatten();
            fs::remove_file(&path)?;
            launches.push(
                match payload.filter(|path| path.is_absolute() && zip_path(path)) {
                    Some(path) => Launch::Zip(path),
                    None => Launch::Show,
                },
            );
        }
        Ok(launches)
    }
}

pub fn zip_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}
