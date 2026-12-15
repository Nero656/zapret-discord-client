use crate::{
    config::{atomic_write, read_bounded},
    core::distribution::Distribution,
    error::{Error, Result},
    system::native::{self, Handle},
    updater::github::now,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, FILETIME},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
        },
    },
};

const LOOKUP: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Identity {
    pub pid: u32,
    pub created: u64,
    pub exe: PathBuf,
    pub strategy: String,
}

impl Identity {
    pub fn uptime(&self) -> u64 {
        age(self.created)
    }

    fn open(&self, access: u32) -> Result<Option<Handle>> {
        let handle = match Handle::from_raw(unsafe { OpenProcess(access, 0, self.pid) }) {
            Ok(handle) => handle,
            Err(Error::System(error)) if error.raw_os_error() == Some(87) => return Ok(None),
            Err(error) => return Err(error),
        };
        if handle.wait_ms(0)?
            || creation(&handle)? != self.created
            || !same_file_path(&image(&handle)?, &self.exe)
        {
            return Ok(None);
        }
        Ok(Some(handle))
    }
}

pub fn uptime(pid: u32) -> Option<u64> {
    let process = Handle::from_raw(unsafe { OpenProcess(LOOKUP, 0, pid) }).ok()?;
    Some(age(creation(&process).ok()?))
}

fn age(created: u64) -> u64 {
    let started = created.saturating_sub(FILETIME_UNIX_EPOCH) / 10_000_000;
    now().saturating_sub(started)
}

pub fn same_file_path(first: &Path, second: &Path) -> bool {
    let simplified = |path: &Path| {
        fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_owned())
            .to_string_lossy()
            .to_uppercase()
    };
    simplified(first) == simplified(second)
}

pub struct Monitor {
    storage: PathBuf,
    pub managed: Option<Identity>,
}

impl Monitor {
    pub fn new(storage: PathBuf) -> Self {
        let managed = read_bounded(&storage, 64 * 1024)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok());
        Self { storage, managed }
    }

    pub fn departed(&mut self, distribution: Option<&Distribution>) -> Result<bool> {
        let Some(identity) = &self.managed else {
            return Ok(false);
        };
        let matches = distribution
            .and_then(|dist| dist.executable().ok())
            .is_some_and(|exe| same_file_path(&identity.exe, &exe));
        if !matches || identity.open(LOOKUP)?.is_none() {
            self.clear()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn start(&mut self, distribution: &Distribution, strategy: &str) -> Result<()> {
        if self.managed.is_some() || !engine_processes()?.is_empty() {
            return Err(Error::invalid(
                "A Zapret process is already active. Close the external instance before starting another.",
            ));
        }
        distribution.prepare_user_lists()?;
        let exe = distribution.executable()?;
        let working = exe
            .parent()
            .ok_or_else(|| Error::invalid("No engine working directory"))?;
        let args: Vec<OsString> = distribution
            .strategy_args(strategy)?
            .into_iter()
            .map(Into::into)
            .collect();
        let handle = native::shell(
            exe.as_os_str(),
            &args,
            Some(working),
            !native::elevated(),
            true,
            true,
        )?
        .ok_or_else(|| Error::invalid("Windows did not return the engine process handle"))?;
        if handle.wait_ms(700)? {
            return Err(Error::invalid(format!(
                "Engine exited during startup (code {})",
                handle.exit_code()?
            )));
        }
        let pid = unsafe { GetProcessId(handle.raw()) };
        let identity = Identity {
            pid,
            created: creation(&handle)?,
            exe,
            strategy: strategy.into(),
        };
        if pid == 0 || !same_file_path(&image(&handle)?, &identity.exe) {
            return Err(Error::invalid(
                "The launched process does not match the selected engine",
            ));
        }
        self.managed = Some(identity);
        if let Some(identity) = &self.managed
            && let Err(error) = serde_json::to_vec(identity)
                .map_err(Error::from)
                .and_then(|identity| atomic_write(&self.storage, &identity))
        {
            tracing::warn!(%error, "The engine is active, but its identity could not be saved for the next manager session");
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        let Some(identity) = &self.managed else {
            return Ok(());
        };
        match stop_matching(identity) {
            Err(Error::System(error))
                if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
                    && !native::elevated() =>
            {
                native::helper(&[
                    "--elevated-stop".into(),
                    identity.pid.to_string().into(),
                    identity.created.to_string().into(),
                    identity.exe.as_os_str().to_owned(),
                ])?;
            }
            result => result?,
        }
        self.clear()
    }

    fn clear(&mut self) -> Result<()> {
        self.managed = None;
        match fs::remove_file(&self.storage) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }
}

pub fn elevated_stop(pid: u32, created: u64, exe: PathBuf) -> Result<()> {
    if !native::elevated()
        || pid == 0
        || created == 0
        || !exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(engine_name)
        || exe
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            != Some("bin")
    {
        return Err(Error::invalid("Invalid elevated stop request"));
    }
    stop_matching(&Identity {
        pid,
        created,
        exe,
        strategy: String::new(),
    })
}

fn stop_matching(identity: &Identity) -> Result<()> {
    if let Some(handle) = identity.open(LOOKUP | PROCESS_TERMINATE)? {
        if unsafe { TerminateProcess(handle.raw(), 0) } == 0 && !handle.wait_ms(0)? {
            return Err(io::Error::last_os_error().into());
        }
        if !handle.wait_ms(6000)? {
            return Err(Error::invalid("The managed engine did not stop in time"));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Running {
    pub pid: u32,
    pub exe: Option<PathBuf>,
}

fn engine_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("winws.exe") || name.eq_ignore_ascii_case("winws2.exe")
}

pub fn engine_processes() -> Result<Vec<Running>> {
    enumerate(engine_name)
}

pub fn enumerate(mut accept: impl FnMut(&str) -> bool) -> Result<Vec<Running>> {
    let snapshot = Handle::from_raw(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = unsafe { Process32FirstW(snapshot.raw(), &mut entry) };
    let mut processes = Vec::new();
    while found != 0 {
        let name = String::from_utf16_lossy(
            &entry.szExeFile[..entry
                .szExeFile
                .iter()
                .position(|ch| *ch == 0)
                .unwrap_or(entry.szExeFile.len())],
        );
        if accept(&name) {
            let pid = entry.th32ProcessID;
            let exe =
                Handle::from_raw(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })
                    .and_then(|handle| image(&handle))
                    .ok();
            processes.push(Running { pid, exe });
        }
        found = unsafe { Process32NextW(snapshot.raw(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(processes)
    } else {
        Err(error.into())
    }
}

fn image(handle: &Handle) -> Result<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.raw(), 0, buffer.as_mut_ptr(), &mut length) } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(OsString::from_wide(
        &buffer[..length as usize],
    )))
}

fn creation(handle: &Handle) -> Result<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe {
        GetProcessTimes(
            handle.raw(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_requires_the_pid_creation_time_and_full_image() {
        let pid = std::process::id();
        let current = Handle::from_raw(unsafe { OpenProcess(LOOKUP, 0, pid) }).unwrap();
        let valid = Identity {
            pid,
            created: creation(&current).unwrap(),
            exe: image(&current).unwrap(),
            strategy: String::new(),
        };
        assert!(valid.open(LOOKUP).unwrap().is_some());
        let old = Identity {
            created: valid.created - 1,
            ..valid.clone()
        };
        assert!(old.open(LOOKUP).unwrap().is_none());
        let other_image = Identity {
            exe: valid.exe.with_file_name("winws.exe"),
            ..valid
        };
        assert!(other_image.open(LOOKUP).unwrap().is_none());
    }
}
