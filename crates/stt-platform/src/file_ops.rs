//! 原子替换与按句柄保护共享目录中的文件.

use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, BOOLEAN, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileRenameInfo, GetFileInformationByHandle, ReplaceFileW,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_RENAME_INFO,
    FILE_SHARE_READ, REPLACE_FILE_FLAGS,
};

/// 同卷改名保持文件标识. 不接管链接或无法确认身份的文件.
pub fn file_identity(file: &File) -> io::Result<String> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // # Safety
    // 句柄在调用期间有效, 输出指向完整的结构体.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)? };
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || info.nNumberOfLinks != 1
        || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
    {
        return Err(io::Error::other("无法确认普通文件身份"));
    }
    Ok(format!(
        "{:08x}{:08x}{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

/// 打开后拒绝其他写入和改名. 校验和后续操作使用同一文件句柄.
pub struct GuardedFile {
    file: File,
    identity: String,
}

impl GuardedFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::options()
            .read(true)
            .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        if file.metadata()?.permissions().readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let identity = file_identity(&file)?;
        Ok(Self { file, identity })
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn sha256(&self) -> io::Result<String> {
        use io::Seek;
        (&self.file).rewind()?;
        crate::hash::sha256_reader(&self.file)
    }

    /// 在同一受保护句柄上读取小型记录, 拒绝超长内容.
    pub fn read_text(&self, limit: u64) -> io::Result<String> {
        use io::{Read, Seek};
        if self.file.metadata()?.len() > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        (&self.file).rewind()?;
        let mut text = String::new();
        (&self.file).read_to_string(&mut text)?;
        Ok(text)
    }

    /// 目标必须为空. 已有文件即使在校验之后才出现, 也不能替换.
    pub fn rename_noclobber(&self, dest: &Path) -> io::Result<()> {
        let name = wide_z(&std::path::absolute(dest)?);
        if name.len() > 32768 || name[..name.len() - 1].contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let header = size_of::<FILE_RENAME_INFO>();
        let bytes = header + name.len() * size_of::<u16>();
        let mut buf = vec![FILE_RENAME_INFO::default(); bytes.div_ceil(header)];
        buf[0].FileNameLength = ((name.len() - 1) * size_of::<u16>()) as u32;
        // # Safety
        // 缓冲区按 FILE_RENAME_INFO 对齐, 头部后预留完整 UTF-16 路径.
        // ReplaceIfExists 和 RootDirectory 保持为零, 路径为绝对路径.
        unsafe {
            let ptr = buf.as_mut_ptr().cast::<u8>();
            let tail = ptr
                .add(offset_of!(FILE_RENAME_INFO, FileName))
                .cast::<u16>();
            tail.copy_from_nonoverlapping(name.as_ptr(), name.len());
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileRenameInfo,
                ptr.cast(),
                bytes as u32,
            )?;
        }
        Ok(())
    }

    pub fn remove(self) -> io::Result<()> {
        let info = FILE_DISPOSITION_INFO {
            DeleteFile: BOOLEAN(1),
        };
        // # Safety
        // 文件由 self 持有, 系统在句柄关闭时删除该文件.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileDispositionInfo,
                std::ptr::from_ref(&info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )?;
        }
        Ok(())
    }
}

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
