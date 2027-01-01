//! 仅供安装向导临时解包执行, 不常驻.

#![windows_subsystem = "windows"]

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [dir, mask, digest] = args.as_slice() else {
        return ExitCode::FAILURE;
    };
    let Some(mask) = mask.to_str().and_then(|s| s.parse::<u8>().ok()) else {
        return ExitCode::FAILURE;
    };
    match stt_update::maintenance::change_state(Path::new(dir), mask, &digest.to_string_lossy()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(stt_update::UpdateError::Busy) => ExitCode::from(2),
        Err(_) => ExitCode::FAILURE,
    }
}
