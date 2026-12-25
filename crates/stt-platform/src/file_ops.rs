//! 原子替换已加载文件 (ReplaceFileW).

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};

fn wide_z(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 用 `replacement` 原子替换 `target`, 可选保留旧文件到 `backup`.
///
/// 已映射的 DLL 也可替换: 旧映射继续生效, 下次加载读新文件.
pub fn replace_file_atomic(
    target: &Path,
    replacement: &Path,
    backup: Option<&Path>,
) -> std::io::Result<()> {
    let target_w = wide_z(target);
    let replacement_w = wide_z(replacement);
    let backup_w = backup.map(wide_z);
    let backup_ptr = backup_w
        .as_ref()
        .map_or(PCWSTR::null(), |wide| PCWSTR(wide.as_ptr()));

    // # Safety
    // 三个路径都以 NUL 结尾且在调用期间有效; 原生 API 只在调用内读取.
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(target_w.as_ptr()),
            PCWSTR(replacement_w.as_ptr()),
            backup_ptr,
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };
    result.map_err(|_| {
        // # Safety
        // 纯查询当前线程的 last error.
        let code = unsafe { GetLastError() }.0;
        std::io::Error::from_raw_os_error(code as i32)
    })
}
