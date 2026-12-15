#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
mod config;
mod core;
mod error;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod state;
#[cfg(windows)]
mod system;
mod updater;
#[cfg(windows)]
mod window;

#[cfg(windows)]
slint::include_modules!();

#[cfg(windows)]
fn main() {
    use std::{ffi::OsStr, path::PathBuf};
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(flag) = args.first().and_then(|value| value.to_str())
        && flag.starts_with("--elevated-")
    {
        let result = match (flag, args.as_slice()) {
            ("--elevated-stop", [_, pid, created, exe]) => {
                match (
                    pid.to_str().and_then(|value| value.parse().ok()),
                    created.to_str().and_then(|value| value.parse().ok()),
                ) {
                    (Some(pid), Some(created)) => {
                        core::process::elevated_stop(pid, created, PathBuf::from(exe))
                    }
                    _ => Err(error::Error::invalid("Invalid stop parameters")),
                }
            }
            ("--elevated-service", [_, action, root, strategy]) if system::native::elevated() => {
                let distribution = core::distribution::Distribution::inspect(&PathBuf::from(root));
                match (
                    action.to_str().and_then(core::service::Command::parse),
                    distribution,
                ) {
                    (Some(action), Ok(distribution)) => core::service::apply(
                        action,
                        &distribution,
                        strategy.to_str().filter(|value| !value.is_empty()),
                    ),
                    (None, _) => Err(error::Error::invalid("Unsupported service action")),
                    (_, Err(error)) => Err(error),
                }
            }
            _ => Err(error::Error::invalid("Unsupported elevated request")),
        };
        if let Err(error) = result {
            rfd::MessageDialog::new()
                .set_title("Zapret Manager")
                .set_level(rfd::MessageLevel::Error)
                .set_description(error.to_string())
                .show();
            std::process::exit(1);
        }
        return;
    }
    let zip = match args.as_slice() {
        [file] if system::instance::zip_path(&PathBuf::from(file)) => Some(PathBuf::from(file)),
        [flag, file]
            if flag == OsStr::new("--import")
                && system::instance::zip_path(&PathBuf::from(file)) =>
        {
            Some(PathBuf::from(file))
        }
        _ => None,
    }
    .map(|path| std::path::absolute(&path).unwrap_or(path));
    if let Err(error) = window::run(zip) {
        rfd::MessageDialog::new()
            .set_title("Zapret Manager")
            .set_level(rfd::MessageLevel::Error)
            .set_description(error.to_string())
            .show();
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Zapret Manager requires Windows.");
}
