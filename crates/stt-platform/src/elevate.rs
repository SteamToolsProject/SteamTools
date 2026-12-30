//! 进程提权: 查询当前令牌是否已提权, 以及经 UAC 启动提权子进程.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject, INFINITE,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ElevateError {
    #[error("已取消管理员授权")]
    Cancelled,
    #[error("请求管理员权限失败 (错误码 {0})")]
    Failed(u32),
}

/// 当前进程是否已提权.
pub fn is_elevated() -> bool {
    // # Safety
    // 只查询当前进程令牌的提权状态, 句柄用后关闭.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// 经 UAC 启动的提权子进程句柄.
pub struct ElevatedProcess {
    handle: HANDLE,
}

// # Safety
// 进程句柄只是内核对象引用, 跨线程移动不改变语义.
unsafe impl Send for ElevatedProcess {}

impl ElevatedProcess {
    pub fn kill(&mut self) {
        if !self.handle.is_invalid() {
            // # Safety
            // handle 来自 ShellExecuteExW 返回的进程句柄.
            let _ = unsafe { TerminateProcess(self.handle, 1) };
        }
    }

    /// 进程是否已退出.
    pub fn try_wait(&mut self) -> bool {
        if self.handle.is_invalid() {
            return true;
        }
        // # Safety
        // 只等待句柄, 不修改进程状态.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }

    pub fn wait(&mut self) {
        if !self.handle.is_invalid() {
            // # Safety
            // 等待进程退出.
            unsafe {
                let _ = WaitForSingleObject(self.handle, INFINITE);
            }
        }
    }
}

impl Drop for ElevatedProcess {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // # Safety
            // 关闭本结构持有的进程句柄.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.contains(' ') || arg.contains('"') {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 以管理员身份启动进程 (弹 UAC); 用户取消返回 `ElevateError::Cancelled`.
pub fn spawn_elevated(
    exe: &Path,
    args: &[String],
    workdir: Option<&Path>,
) -> Result<ElevatedProcess, ElevateError> {
    let file = wide(exe.as_os_str());
    let params = wide(OsStr::new(&join_args(args)));
    let dir = workdir.map(|path| wide(path.as_os_str()));
    // # Safety
    // ShellExecuteExW 需要 COM; 已初始化时返回错误码, 忽略即可.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir
            .as_ref()
            .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr())),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // # Safety
    // info 字段指向本栈帧内有效的宽串.
    // CoUninitialize 可能改写线程错误码, 先保存用户取消等结果.
    let result = unsafe { ShellExecuteExW(&mut info) };
    let error = result.err().map(|_| unsafe { GetLastError() });
    if com.is_ok() {
        // # Safety
        // 与上面的 CoInitializeEx 配对.
        unsafe { CoUninitialize() };
    }
    if let Some(code) = error {
        if code == ERROR_CANCELLED {
            return Err(ElevateError::Cancelled);
        }
        return Err(ElevateError::Failed(code.0));
    }
    if info.hProcess.is_invalid() {
        return Err(ElevateError::Failed(0));
    }
    Ok(ElevatedProcess {
        handle: info.hProcess,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_args_quotes_paths_with_spaces() {
        let args = vec![
            "--dll".to_owned(),
            r"fixture root\connect\example.dll".to_owned(),
            "--port".to_owned(),
            "1234".to_owned(),
        ];
        assert_eq!(
            join_args(&args),
            r#"--dll "fixture root\connect\example.dll" --port 1234"#
        );
    }

    #[test]
    fn elevation_probe_is_callable() {
        let _ = is_elevated();
    }
}
