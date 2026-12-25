//! 游戏进程库注入: 配置镜像 + 每进程一次注入.
//!
//! 对照上游 `Injection.cpp`: 仅对已识别的游戏进程按架构选择 x64/x86 库,
//! 失败只记日志, 不阻断游戏启动.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use stt_core::AppId;
use stt_platform::ProcessArch;

const MAX_INJECTED_PROCESSES: usize = 256;

#[derive(Default)]
struct InjectState {
    enabled: bool,
    steam_root: Option<PathBuf>,
    library_x64: String,
    library_x86: String,
    injected: HashSet<(u32, u64)>,
}

static INJECT: OnceLock<Mutex<InjectState>> = OnceLock::new();

fn inject_state() -> &'static Mutex<InjectState> {
    INJECT.get_or_init(|| Mutex::new(InjectState::default()))
}

fn emit_log(line: &str) {
    crate::ipc::hooks::emit_log(line);
}

/// 配置注入开关与库路径; 由宿主在配置同步时调用.
pub fn configure_inject(enabled: bool, library_x64: &str, library_x86: &str, steam_root: &Path) {
    let mut state = inject_state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    state.enabled = enabled;
    state.steam_root = Some(steam_root.to_path_buf());
    state.library_x64 = library_x64.trim().to_owned();
    state.library_x86 = library_x86.trim().to_owned();
}

fn resolve_library_path(root: &Path, configured: &str) -> PathBuf {
    let candidate = Path::new(configured);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    }
}

/// 对已识别的游戏进程尝试注入; 同一进程只尝试一次.
pub(crate) fn maybe_inject_game_process(pid: u32, creation_time: u64, app_id: AppId) {
    let (enabled, root, library_x64, library_x86) = {
        let state = inject_state()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (
            state.enabled,
            state.steam_root.clone(),
            state.library_x64.clone(),
            state.library_x86.clone(),
        )
    };
    if !enabled || pid == 0 {
        return;
    }
    let Some(root) = root else {
        return;
    };
    let key = (pid, creation_time);
    {
        let mut state = inject_state()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.injected.contains(&key) {
            return;
        }
        if state.injected.len() >= MAX_INJECTED_PROCESSES {
            state.injected.clear();
        }
        state.injected.insert(key);
    }
    let arch = stt_platform::process_arch(pid);
    let configured = match arch {
        ProcessArch::X64 => library_x64.as_str(),
        ProcessArch::X86 => library_x86.as_str(),
        ProcessArch::Unknown => "",
    };
    if configured.is_empty() {
        emit_log(&format!(
            "inject_skipped app={app_id} pid={pid} arch={} reason=no_library",
            arch.as_str()
        ));
        return;
    }
    let path = resolve_library_path(&root, configured);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !path.is_file() {
        emit_log(&format!(
            "inject_skipped app={app_id} pid={pid} arch={} reason=missing file={file_name}",
            arch.as_str()
        ));
        return;
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
    {
        emit_log(&format!(
            "inject_skipped app={app_id} pid={pid} arch={} reason=not_dll file={file_name}",
            arch.as_str()
        ));
        return;
    }
    match stt_platform::inject_library(pid, &path) {
        Ok(()) => emit_log(&format!(
            "inject_ok app={app_id} pid={pid} arch={} file={file_name}",
            arch.as_str()
        )),
        Err(error) => emit_log(&format!(
            "inject_failed app={app_id} pid={pid} arch={} file={file_name} error={error}",
            arch.as_str()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_and_absolute_paths() {
        let root = Path::new(r"C:\Steam");
        assert_eq!(
            resolve_library_path(root, "mods/x64.dll"),
            PathBuf::from(r"C:\Steam\mods/x64.dll")
        );
        assert_eq!(
            resolve_library_path(root, r"D:\other\x64.dll"),
            PathBuf::from(r"D:\other\x64.dll")
        );
    }

    #[test]
    fn disabled_inject_is_noop() {
        configure_inject(false, "x64.dll", "x86.dll", Path::new(r"C:\Steam"));
        maybe_inject_game_process(1234, 1, 42);
        let state = inject_state().lock().unwrap();
        assert!(state.injected.is_empty());
    }
}
