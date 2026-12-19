#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
mod firmware;

#[cfg(target_os = "linux")]
mod host;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match host::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("uart-bench: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
