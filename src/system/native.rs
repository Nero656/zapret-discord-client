use crate::error::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        Registry::{
            HKEY, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegDeleteKeyValueW,
            RegGetValueW, RegSetKeyValueW,
        },
        Threading::{GetExitCodeProcess, WaitForSingleObject},
    },
    UI::{
        Shell::{
            IsUserAnAdmin, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            ShellExecuteExW,
        },
        WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL},
    },
};

pub fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

pub struct Handle(isize);

impl Handle {
    pub fn from_raw(handle: HANDLE) -> Result<Self> {
        if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self(handle as isize))
    }

    pub fn raw(&self) -> HANDLE {
        self.0 as HANDLE
    }

    pub fn wait_ms(&self, ms: u32) -> Result<bool> {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        match unsafe { WaitForSingleObject(self.raw(), ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error().into()),
        }
    }

    pub fn exit_code(&self) -> Result<u32> {
        let mut code = 0;
        if unsafe { GetExitCodeProcess(self.raw(), &mut code) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(code)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.raw()) };
    }
}

pub fn shell(
    program: &OsStr,
    arguments: &[OsString],
    working_directory: Option<&Path>,
    elevated: bool,
    hidden: bool,
    track: bool,
) -> Result<Option<Handle>> {
    let file = wide(program);
    let verb = wide(if elevated { "runas" } else { "open" });
    let arguments = command_line(arguments);
    let parameters = wide(&arguments);
    let directory = working_directory.map(wide);
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | if track { SEE_MASK_NOCLOSEPROCESS } else { 0 },
        lpFile: file.as_ptr(),
        lpVerb: verb.as_ptr(),
        lpParameters: if arguments.is_empty() {
            ptr::null()
        } else {
            parameters.as_ptr()
        },
        lpDirectory: directory
            .as_ref()
            .map_or(ptr::null(), |value| value.as_ptr()),
        nShow: if hidden { SW_HIDE } else { SW_SHOWNORMAL },
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut execute) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if track {
        return Ok(Some(Handle::from_raw(execute.hProcess)?));
    }
    Ok(None)
}

pub fn command_line(arguments: &[OsString]) -> OsString {
    let mut result = Vec::new();
    for (index, argument) in arguments.iter().enumerate() {
        if index != 0 {
            result.push(b' ' as u16);
        }
        if !argument.is_empty()
            && !argument
                .encode_wide()
                .any(|value| matches!(value, 9 | 32 | 34))
        {
            result.extend(argument.encode_wide());
            continue;
        }
        result.push(b'"' as u16);
        let mut slashes = 0;
        for value in argument.encode_wide() {
            if value == b'\\' as u16 {
                slashes += 1;
                continue;
            }
            if value == b'"' as u16 {
                result.extend(std::iter::repeat_n(b'\\' as u16, slashes + 1));
            }
            result.extend(std::iter::repeat_n(b'\\' as u16, slashes));
            slashes = 0;
            result.push(value);
        }
        result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
        result.push(b'"' as u16);
    }
    OsString::from_wide(&result)
}

pub fn elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn helper(arguments: &[OsString]) -> Result<()> {
    let exe = std::env::current_exe()?;
    let handle = shell(exe.as_os_str(), arguments, None, true, true, true)?
        .ok_or_else(|| Error::invalid("Windows did not return an elevated process handle"))?;
    while !handle.wait_ms(1000)? {}
    let status = handle.exit_code()?;
    if status != 0 {
        return Err(Error::invalid(format!(
            "Elevated operation failed (Windows status {status})"
        )));
    }
    Ok(())
}

pub fn system_directory() -> Result<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let size = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if size == 0 || size >= buffer.len() {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..size])))
}

pub fn command(relative: &str) -> Result<Command> {
    let mut command = Command::new(system_directory()?.join(relative));
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok(command)
}

pub fn read_registry_string(hive: HKEY, path: &str, name: &str) -> io::Result<String> {
    let mut data = vec![0u16; 32768];
    let mut size = (data.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            hive,
            wide(path).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(String::from_utf16_lossy(
        &data[..(size as usize / 2).saturating_sub(1)],
    ))
}

pub fn registry_dword(hive: HKEY, path: &str, name: &str) -> io::Result<u32> {
    let mut result = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            hive,
            wide(path).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&mut result as *mut u32).cast(),
            &mut size,
        )
    };
    if status != 0 {
        Err(io::Error::from_raw_os_error(status as i32))
    } else {
        Ok(result)
    }
}

pub fn dark_mode() -> bool {
    registry_dword(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    )
    .unwrap_or(0)
        == 0
}

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APP: &str = "Zapret Manager";

pub fn autostart(enabled: bool) -> Result<()> {
    let key = wide(RUN);
    let name = wide(APP);
    let status = if enabled {
        let argument = command_line(&[
            std::env::current_exe()?.into_os_string(),
            "--autostart".into(),
        ]);
        let data = wide(argument);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (2 * data.len()) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) }
    };
    if status == 0 || (!enabled && status == 2) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32).into())
    }
}

pub fn autostart_enabled() -> bool {
    read_registry_string(HKEY_CURRENT_USER, RUN, APP).is_ok()
}
