use crate::{
    config::read_bounded,
    core::{distribution::Distribution, process, service},
    error::Result,
    system::native,
};
use std::path::Path;
use windows_service::service::ServiceState;
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

#[derive(Clone, Copy)]
pub enum Level {
    Passed,
    Warning,
    Failed,
    NotChecked,
}

impl Level {
    pub fn key(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Warning => "warning",
            Self::Failed => "failed",
            Self::NotChecked => "not-checked",
        }
    }
}

pub struct Finding {
    pub title: &'static str,
    pub description: &'static str,
    pub level: Level,
    pub technical: Option<String>,
}

pub fn run(root: &Path) -> Vec<Finding> {
    let installation = Distribution::inspect(root);
    let mut distribution = finding(
        "diag-install",
        installation.is_ok(),
        "diag-install-ok",
        "diag-install-fail",
        Level::Failed,
    );
    distribution.technical = installation.err().map(|error| error.to_string());
    let mut report = vec![distribution];
    for (name, title) in [("BFE", "diag-bfe"), ("WinDivert", "diag-driver")] {
        let current = service::snapshot(name);
        report.push(if current.problem.is_some() {
            Finding {
                title,
                description: "diag-service-query",
                level: Level::NotChecked,
                technical: current.problem,
            }
        } else {
            finding(
                title,
                current.state == Some(ServiceState::Running),
                "diag-service-on",
                "diag-service-off",
                if name == "BFE" {
                    Level::Failed
                } else {
                    Level::Warning
                },
            )
        });
    }
    let current = service::zapret();
    report.push(if current.problem.is_some() {
        Finding {
            title: "service",
            description: "diag-service-query",
            level: Level::NotChecked,
            technical: current.problem,
        }
    } else {
        finding(
            "service",
            current.state == Some(ServiceState::Running),
            "diag-service-on",
            "diag-service-off",
            Level::Warning,
        )
    });
    report.push(match process::engine_processes() {
        Ok(items) => finding(
            "diag-process",
            !items.is_empty(),
            "diag-process-on",
            "diag-process-off",
            Level::Warning,
        ),
        Err(_) => unknown("diag-process"),
    });
    let path = root.to_string_lossy();
    report.push(finding(
        "diag-path",
        path.is_ascii()
            && !path.to_ascii_lowercase().contains("onedrive")
            && !path.starts_with("\\\\"),
        "diag-path-ok",
        "diag-path-warn",
        Level::Warning,
    ));
    report.push(finding(
        "diag-privileges",
        native::elevated(),
        "diag-admin",
        "diag-user",
        Level::Warning,
    ));
    const INTERNET: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    report.push(
        match native::registry_dword(HKEY_CURRENT_USER, INTERNET, "ProxyEnable") {
            Ok(value) => finding(
                "diag-proxy",
                value == 0,
                "diag-proxy-off",
                "diag-proxy-on",
                Level::Warning,
            ),
            Err(error) if error.raw_os_error() == Some(2) => finding(
                "diag-proxy",
                true,
                "diag-proxy-off",
                "diag-proxy-on",
                Level::Warning,
            ),
            Err(_) => unknown("diag-proxy"),
        },
    );
    let dns = command_output(
        "WindowsPowerShell/v1.0/powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "if (Get-DnsClientServerAddress -ErrorAction Stop | Where-Object ServerAddresses) { exit 0 } else { exit 4 }",
        ],
    );
    report.push(match dns {
        Ok((0, _)) => finding(
            "diag-dns",
            true,
            "diag-dns-ok",
            "diag-dns-fail",
            Level::Warning,
        ),
        Ok((4, _)) => finding(
            "diag-dns",
            false,
            "diag-dns-ok",
            "diag-dns-fail",
            Level::Failed,
        ),
        _ => unknown("diag-dns"),
    });
    report.push(
        match command_output("netsh.exe", &["interface", "tcp", "show", "global"]) {
            Ok((0, contents)) => {
                let content = String::from_utf8_lossy(&contents).to_ascii_lowercase();
                if let Some(line) = content.lines().find(|line| line.contains("timestamps")) {
                    finding(
                        "diag-tcp",
                        line.contains("enabled"),
                        "diag-tcp-on",
                        "diag-tcp-off",
                        Level::Warning,
                    )
                } else {
                    unknown("diag-tcp")
                }
            }
            _ => unknown("diag-tcp"),
        },
    );
    report.push(
        match process::enumerate(|name| {
            let name = name.to_ascii_lowercase();
            [
                "adguard",
                "goodbyedpi",
                "check point",
                "smartbyte",
                "killer",
                "happservice",
                "wireguard",
                "openvpn",
            ]
            .iter()
            .any(|pattern| name.contains(pattern))
        }) {
            Ok(items) => finding(
                "diag-conflicts",
                items.is_empty(),
                "diag-conflicts-none",
                "diag-conflicts-found",
                Level::Warning,
            ),
            Err(_) => unknown("diag-conflicts"),
        },
    );
    report.push(
        match native::system_directory()
            .and_then(|path| read_bounded(&path.join("drivers/etc/hosts"), 256 * 1024))
        {
            Ok(data) => {
                let contents = String::from_utf8_lossy(&data).to_ascii_lowercase();
                let related = contents
                    .lines()
                    .flat_map(|line| line.split('#').next())
                    .flat_map(|line| line.split_whitespace().skip(1))
                    .any(|host| {
                        ["youtube.com", "youtu.be"].iter().any(|domain| {
                            host == *domain
                                || host
                                    .strip_suffix(domain)
                                    .is_some_and(|prefix| prefix.ends_with('.'))
                        })
                    });
                finding(
                    "diag-hosts",
                    !related,
                    "diag-hosts-clear",
                    "diag-hosts-warn",
                    Level::Warning,
                )
            }
            Err(_) => unknown("diag-hosts"),
        },
    );
    report
}

fn finding(
    title: &'static str,
    success: bool,
    yes: &'static str,
    no: &'static str,
    bad: Level,
) -> Finding {
    Finding {
        title,
        description: if success { yes } else { no },
        level: if success { Level::Passed } else { bad },
        technical: None,
    }
}

fn unknown(title: &'static str) -> Finding {
    Finding {
        title,
        description: "diag-no-result",
        level: Level::NotChecked,
        technical: None,
    }
}

fn command_output(tool: &str, args: &[&str]) -> Result<(i32, Vec<u8>)> {
    let output = native::command(tool)?.args(args).output()?;
    Ok((output.status.code().unwrap_or(-1), output.stdout))
}
