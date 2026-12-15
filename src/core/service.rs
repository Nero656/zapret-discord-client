use crate::{
    core::{
        distribution::{Distribution, Generation, redirected},
        process::{engine_processes, same_file_path},
    },
    error::{Error, Result},
    system::native,
};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    service::{
        Service, ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceState,
        ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_SZ, RegSetKeyValueW};

const NAME: &str = "zapret";
const STRATEGY: &str = "zapret-discord-youtube";
const SERVICE_KEY: &str = "SYSTEM\\CurrentControlSet\\Services\\zapret";

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub state: Option<ServiceState>,
    pub startup: Option<ServiceStartType>,
    pub command: Option<PathBuf>,
    pub strategy: Option<String>,
    pub pid: Option<u32>,
    pub problem: Option<String>,
    pub exit_code: Option<String>,
}

impl Snapshot {
    pub fn missing(&self) -> bool {
        self.state.is_none() && self.problem.is_none()
    }

    pub fn allows_standalone(&self) -> bool {
        self.missing() || (self.state == Some(ServiceState::Stopped) && self.pid.is_none())
    }

    pub fn belongs_to(&self, distribution: &Distribution) -> bool {
        self.command
            .as_ref()
            .and_then(|command| binary(command))
            .zip(distribution.executable().ok())
            .is_some_and(|(image, exe)| same_file_path(&image, &exe))
    }

    pub fn uses_directory(&self, root: &Path) -> bool {
        self.command
            .as_ref()
            .and_then(|command| binary(command))
            .and_then(|exe| exe.parent()?.parent().map(Path::to_owned))
            .is_some_and(|directory| same_file_path(&directory, root))
    }
}

pub fn snapshot(name: &str) -> Snapshot {
    let mut snapshot = Snapshot {
        state: None,
        startup: None,
        command: None,
        strategy: None,
        pid: None,
        problem: None,
        exit_code: None,
    };
    let result = (|| {
        let scm = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let status_service = scm.open_service(name, ServiceAccess::QUERY_STATUS)?;
        let status = status_service.query_status()?;
        snapshot.state = Some(status.current_state);
        snapshot.pid = status.process_id.filter(|pid| *pid != 0);
        let exit = match status.exit_code {
            windows_service::service::ServiceExitCode::Win32(code)
            | windows_service::service::ServiceExitCode::ServiceSpecific(code) => code,
        };
        snapshot.exit_code = (exit != 0 && exit != 1077).then(|| exit.to_string());
        if name == NAME {
            let config = scm
                .open_service(name, ServiceAccess::QUERY_CONFIG)?
                .query_config()?;
            snapshot.startup = Some(config.start_type);
            snapshot.command = Some(config.executable_path);
            snapshot.strategy =
                native::read_registry_string(HKEY_LOCAL_MACHINE, SERVICE_KEY, STRATEGY).ok();
        }
        Ok::<_, windows_service::Error>(())
    })();
    if let Err(error) = result
        && (snapshot.state.is_some() || code(&error) != Some(1060))
    {
        snapshot.problem = Some(describe(error));
    }
    snapshot
}

pub fn zapret() -> Snapshot {
    snapshot(NAME)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Install,
    Reinstall,
    Start,
    Stop,
    Restart,
    Remove,
}

impl Command {
    pub fn key(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Reinstall => "reinstall",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Remove => "remove",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        [
            Self::Install,
            Self::Reinstall,
            Self::Start,
            Self::Stop,
            Self::Restart,
            Self::Remove,
        ]
        .into_iter()
        .find(|action| action.key() == key)
    }
}

pub fn manage(command: Command, distribution: &Distribution, strategy: Option<&str>) -> Result<()> {
    match apply(command, distribution, strategy) {
        Err(Error::System(error)) if error.raw_os_error() == Some(5) && !native::elevated() => {
            native::helper(&[
                "--elevated-service".into(),
                command.key().into(),
                distribution.root.as_os_str().to_owned(),
                strategy.unwrap_or_default().into(),
            ])
        }
        result => result,
    }
}

pub fn apply(command: Command, distribution: &Distribution, strategy: Option<&str>) -> Result<()> {
    let before = zapret();
    if command != Command::Install && !before.belongs_to(distribution) {
        return Err(Error::invalid(
            "The service executable does not belong to this installation",
        ));
    }
    if command == Command::Install && !before.missing() {
        return Err(Error::invalid(
            "A Zapret service already exists or could not be inspected",
        ));
    }
    if matches!(
        command,
        Command::Start | Command::Restart | Command::Install | Command::Reinstall
    ) && engine_processes()?
        .into_iter()
        .any(|process| Some(process.pid) != before.pid)
    {
        return Err(Error::invalid(
            "Stop standalone and external Zapret instances before starting the service",
        ));
    }
    let rights = if command == Command::Install {
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE
    } else {
        ServiceManagerAccess::CONNECT
    };
    let scm = ServiceManager::local_computer(None::<&str>, rights).map_err(scm_error)?;
    let access = match command {
        Command::Start => ServiceAccess::QUERY_STATUS | ServiceAccess::START,
        Command::Stop => ServiceAccess::QUERY_STATUS | ServiceAccess::STOP,
        Command::Restart => {
            ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP
        }
        Command::Remove => {
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE
        }
        Command::Reinstall => {
            ServiceAccess::QUERY_STATUS
                | ServiceAccess::START
                | ServiceAccess::STOP
                | ServiceAccess::CHANGE_CONFIG
        }
        Command::Install => {
            ServiceAccess::QUERY_STATUS
                | ServiceAccess::START
                | ServiceAccess::STOP
                | ServiceAccess::DELETE
        }
    };
    let configure = matches!(command, Command::Install | Command::Reinstall);
    if configure || matches!(command, Command::Start | Command::Restart) {
        verify_protected_tree(&distribution.root)?;
    }
    let info = if configure {
        Some(service_info(
            distribution,
            strategy.ok_or_else(|| Error::invalid("Select a service strategy"))?,
        )?)
    } else {
        None
    };
    let service = match (&info, command) {
        (Some(info), Command::Install) => scm.create_service(info, access).map_err(scm_error)?,
        _ => scm.open_service(NAME, access).map_err(scm_error)?,
    };
    match command {
        Command::Start => start(&service),
        Command::Stop => stop(&service),
        Command::Restart => {
            stop(&service)?;
            start(&service)
        }
        Command::Remove => {
            stop(&service)?;
            service.delete().map_err(scm_error)
        }
        Command::Install | Command::Reinstall => {
            let change = (|| {
                if command == Command::Reinstall {
                    stop(&service)?;
                    if let Some(info) = &info {
                        service.change_config(info).map_err(scm_error)?;
                    }
                }
                save_strategy(strategy.unwrap_or_default())?;
                start(&service)
            })();
            if change.is_err() && command == Command::Install {
                let _ = stop(&service);
                service.delete().map_err(scm_error)?;
            }
            change
        }
    }
}

fn service_info(distribution: &Distribution, strategy: &str) -> Result<ServiceInfo> {
    for (name, _) in crate::core::distribution::USER_LISTS {
        crate::core::distribution::checked(&distribution.root, &Path::new("lists").join(name), false)
            .map_err(|_| Error::invalid("Create the upstream user lists in the protected installation before configuring the service"))?;
    }
    let root = distribution
        .root
        .to_str()
        .ok_or_else(|| Error::invalid("Unsupported Unicode in service path"))?;
    let mut args = Vec::new();
    if distribution.generation == Generation::Winws2 {
        args.push("--chdir".into());
    }
    for arg in distribution.strategy_args(strategy)? {
        let arg = if distribution.generation == Generation::Winws {
            arg.replace("..\\lists\\", &format!("{root}\\lists\\"))
                .replace("=.\\", &format!("={root}\\bin\\"))
        } else {
            arg
        };
        args.push(arg.into());
    }
    Ok(ServiceInfo {
        name: NAME.into(),
        display_name: NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: distribution.executable()?,
        launch_arguments: args,
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    })
}

fn save_strategy(strategy: &str) -> Result<()> {
    let value = native::wide(Path::new(strategy).file_stem().unwrap_or_default());
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            native::wide(SERVICE_KEY).as_ptr(),
            native::wide(STRATEGY).as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32).into())
    }
}

fn start(service: &Service) -> Result<()> {
    match service.query_status().map_err(scm_error)?.current_state {
        ServiceState::Running => return Ok(()),
        ServiceState::StartPending => {}
        ServiceState::Stopped => service.start(&[] as &[&OsStr]).map_err(scm_error)?,
        _ => {
            return Err(Error::invalid(
                "Wait for the current service transition to finish",
            ));
        }
    }
    wait(service, ServiceState::Running)
}

fn stop(service: &Service) -> Result<()> {
    match service.query_status().map_err(scm_error)?.current_state {
        ServiceState::Stopped => return Ok(()),
        ServiceState::StopPending => {}
        ServiceState::StartPending => {
            wait(service, ServiceState::Running)?;
            service.stop().map_err(scm_error)?;
        }
        _ => {
            service.stop().map_err(scm_error)?;
        }
    }
    wait(service, ServiceState::Stopped)
}

fn wait(service: &Service, desired: ServiceState) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(14);
    while Instant::now() < deadline {
        let state = service.query_status().map_err(scm_error)?;
        if state.current_state == desired {
            return Ok(());
        }
        if desired == ServiceState::Running && state.current_state == ServiceState::Stopped {
            return Err(Error::invalid(format!(
                "Service exited during startup: {:?}",
                state.exit_code
            )));
        }
        thread::sleep(Duration::from_millis(180));
    }
    Err(Error::invalid("Service transition timed out"))
}

fn binary(command: &Path) -> Option<PathBuf> {
    let command = command.to_str()?.trim();
    let image = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"')?.0
    } else {
        let index = command.to_ascii_lowercase().find(".exe")?;
        let image = &command[..index + 4];
        if image.contains(' ') {
            return None;
        }
        image
    };
    Some(PathBuf::from(image))
}

fn code(error: &windows_service::Error) -> Option<i32> {
    match error {
        windows_service::Error::Winapi(error) => error.raw_os_error(),
        _ => None,
    }
}

fn describe(error: windows_service::Error) -> String {
    match code(&error) {
        Some(5) => "Windows denied access to the service (5)".into(),
        Some(1072) => {
            "Windows marked this service for deletion (1072). Close open Services consoles and retry."
                .into()
        }
        _ => format!("SCM: {error}: {:?}", code(&error)),
    }
}

fn scm_error(error: windows_service::Error) -> Error {
    if code(&error) == Some(5) {
        return io::Error::from_raw_os_error(5).into();
    }
    Error::invalid(describe(error))
}

fn verify_protected_tree(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    let mut inspected = 0;
    for ancestor in root
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        let metadata = fs::symlink_metadata(ancestor)?;
        if redirected(&metadata) || !metadata.is_dir() {
            return Err(Error::invalid(
                "A service installation cannot traverse a redirected directory",
            ));
        }
        permissions::verify(ancestor, true)?;
    }
    while let Some(path) = pending.pop() {
        let info = fs::symlink_metadata(&path)?;
        inspected += 1;
        if inspected > 4096 || redirected(&info) || (!info.is_file() && !info.is_dir()) {
            return Err(Error::invalid(
                "Unsafe or excessive files in the service installation",
            ));
        }
        permissions::verify(&path, false)?;
        if info.is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(())
}

mod permissions {
    use super::*;
    use std::{ffi::c_void, ptr};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
            Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, GetAce, OWNER_SECURITY_INFORMATION, PSID,
        },
    };

    struct Local(*mut c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            unsafe { LocalFree(self.0) };
        }
    }

    fn trusted(sid: PSID) -> bool {
        let mut output = ptr::null_mut();
        if sid.is_null() || unsafe { ConvertSidToStringSidW(sid, &mut output) } == 0 {
            return false;
        }
        let _owned = Local(output.cast());
        let length = (0..256)
            .find(|index| unsafe { *output.add(*index) } == 0)
            .unwrap_or(0);
        let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(output, length) });
        matches!(
            value.as_str(),
            "S-1-5-18"
                | "S-1-5-32-544"
                | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
        )
    }

    pub fn verify(path: &Path, ancestor: bool) -> Result<()> {
        let mut owner = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = unsafe {
            GetNamedSecurityInfoW(
                native::wide(path).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        let _descriptor = Local(descriptor);
        let unsafe_path = || {
            Error::invalid(format!(
                "The Windows service needs administrator-owned files protected from non-administrator writes. Unsafe ACL: {}",
                path.display()
            ))
        };
        if dacl.is_null() || !trusted(owner) {
            return Err(unsafe_path());
        }
        const DELETE_OR_ADMIN: u32 =
            0x4000_0000 | 0x1000_0000 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x40;
        let mask = DELETE_OR_ADMIN
            | if ancestor {
                0
            } else {
                0x2 | 0x4 | 0x10 | 0x100
            };
        for index in 0..unsafe { (*dacl).AceCount } {
            let mut ace = ptr::null_mut();
            if unsafe { GetAce(dacl, u32::from(index), &mut ace) } == 0 || ace.is_null() {
                return Err(unsafe_path());
            }
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            if header.AceFlags & 0x08 != 0 {
                continue; // An inherit-only ACE does not apply to this object.
            }
            match header.AceType {
                0 if usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>() => {
                    let allow = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
                    if allow.Mask & mask != 0
                        && !trusted((&raw const allow.SidStart).cast_mut().cast())
                    {
                        return Err(unsafe_path());
                    }
                }
                1 => {} // A deny cannot grant write access.
                _ => return Err(unsafe_path()),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_requires_a_missing_or_stopped_service() {
        let mut service = Snapshot {
            state: None,
            startup: None,
            command: None,
            strategy: None,
            pid: None,
            problem: None,
            exit_code: None,
        };
        assert!(service.allows_standalone());

        service.problem = Some("Access denied".into());
        assert!(!service.allows_standalone());

        // The service status can be readable even if its configuration is protected.
        service.state = Some(ServiceState::Stopped);
        assert!(service.allows_standalone());

        service.pid = Some(42);
        assert!(!service.allows_standalone());
        service.pid = None;
        for state in [
            ServiceState::StartPending,
            ServiceState::StopPending,
            ServiceState::Running,
            ServiceState::Paused,
            ServiceState::PausePending,
            ServiceState::ContinuePending,
        ] {
            service.state = Some(state);
            assert!(!service.allows_standalone(), "{state:?}");
        }
    }
}
