//! DevTools pipe: 用继承的 fd 3/4 传 CDP 消息.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, UpdateProcThreadAttribute,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW, STARTUPINFOW,
};

/// CRT fd 标志: 该 fd 已打开.
const FOPEN: u8 = 0x01;
/// CRT fd 标志: 该 fd 是管道.
const FPIPE: u8 = 0x08;

/// Chromium 读 CDP 的 fd.
pub const CHILD_READ_FD: usize = 3;
/// Chromium 写 CDP 的 fd.
pub const CHILD_WRITE_FD: usize = 4;
/// fd 表要覆盖 0..=4, 前三个留空.
const FD_TABLE_LEN: usize = 5;

/// 少了这个位, 句柄白名单会被忽略.
pub const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;

/// 读别人传来的 lpStartupInfo 前做合理性检查.
pub const STARTUPINFOW_SIZE: usize = std::mem::size_of::<STARTUPINFOW>();

/// 构造 CRT fd 继承块, 未打开的槽写 INVALID_HANDLE_VALUE.
pub fn crt_fd_block(fds: &[Option<usize>]) -> Vec<u8> {
    let count = fds.len();
    let mut out = Vec::with_capacity(4 + count * (1 + std::mem::size_of::<usize>()));
    // 每个 fd 至少占 9 字节, 所以 slice 长度不可能溢出 u32.
    out.extend_from_slice(&(count as u32).to_ne_bytes());
    for fd in fds {
        out.push(if fd.is_some() { FOPEN | FPIPE } else { 0 });
    }
    for fd in fds {
        // 未占用的槽必须写 INVALID_HANDLE_VALUE, 不能写 0, 0 是合法句柄.
        let raw = fd.unwrap_or(INVALID_HANDLE_VALUE.0 as usize);
        out.extend_from_slice(&raw.to_ne_bytes());
    }
    out
}

/// 父进程这一侧的 CDP 管道端点.
#[derive(Debug)]
pub struct DevToolsPipe {
    /// 我们写, 子进程从 fd 3 读.
    writer: OwnedHandle,
    /// 子进程往 fd 4 写, 我们读.
    reader: OwnedHandle,
}

impl DevToolsPipe {
    /// 写一条 CDP 消息, 自动补 \0 结束符.
    pub fn send(&self, msg: &str) -> io::Result<()> {
        let mut buf = Vec::with_capacity(msg.len() + 1);
        buf.extend_from_slice(msg.as_bytes());
        buf.push(0);
        let mut off = 0usize;
        while off < buf.len() {
            let mut written = 0u32;
            // SAFETY: 句柄由 OwnedHandle 保有且未关闭; 缓冲与长度来自同一个切片.
            unsafe {
                WriteFile(
                    HANDLE(self.writer.as_raw_handle()),
                    Some(&buf[off..]),
                    Some(&mut written),
                    None,
                )
            }
            .map_err(io::Error::other)?;
            if written == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "devtools pipe closed",
                ));
            }
            off += written as usize;
        }
        Ok(())
    }

    /// 读若干字节, 返回 0 表示对端已关闭. 管道无超时, 调用方需保证有数据可读.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0u32;
        // SAFETY: 句柄由 OwnedHandle 保有且未关闭; 缓冲与长度来自同一个切片.
        unsafe {
            ReadFile(
                HANDLE(self.reader.as_raw_handle()),
                Some(buf),
                Some(&mut got),
                None,
            )
        }
        .map_err(io::Error::other)?;
        Ok(got as usize)
    }
}

/// 持有传给 CreateProcessW 的缓冲, 必须活到调用返回.
pub struct ChildPipeLaunch {
    startup: Box<STARTUPINFOEXW>,
    /// 属性列表按裸指针引用, 只为保活, 不读.
    _attr_buf: Vec<u8>,
    /// 属性列表按裸指针引用, 只为保活, 不读.
    _inherit_handles: Box<[HANDLE; 2]>,
    /// lpReserved2 指向它, 只为保活, 不读.
    _crt_block: Vec<u8>,
    /// 交给子进程的两端, CreateProcessW 返回后即可丢弃.
    _child_read: OwnedHandle,
    _child_write: OwnedHandle,
}

impl ChildPipeLaunch {
    /// 传给 CreateProcessW 的 lpStartupInfo, 需配合 EXTENDED_STARTUPINFO_PRESENT 和 bInheritHandles.
    /// 移动结构体不影响堆上缓冲.
    pub fn startup_info(&self) -> *const c_void {
        std::ptr::from_ref(&*self.startup).cast()
    }
}

impl Drop for ChildPipeLaunch {
    fn drop(&mut self) {
        if !self.startup.lpAttributeList.0.is_null() {
            // SAFETY: 该列表由 build_handle_list_attributes 初始化过, 且只销毁一次
            // (Drop 只跑一次). 字段在 Drop::drop 之后才释放, 销毁时缓冲仍然有效.
            unsafe { DeleteProcThreadAttributeList(self.startup.lpAttributeList) };
        }
    }
}

/// 建一对 CDP 管道, 并备好传给 CreateProcessW 的参数. 返回 None 表示不注入.
///
/// # Safety
/// template 须为合法的 STARTUPINFOW 指针, 或空.
pub unsafe fn prepare_devtools_pipe(
    template: *const c_void,
) -> Option<(DevToolsPipe, ChildPipeLaunch)> {
    let (child_read, our_write) = create_pipe_pair()?;
    let (our_read, child_write) = create_pipe_pair()?;
    // 我们留着的两端不继承, 再清一道.
    set_inheritable(&our_write, false)?;
    set_inheritable(&our_read, false)?;
    set_inheritable(&child_read, true)?;
    set_inheritable(&child_write, true)?;

    let mut startup = Box::new(STARTUPINFOEXW::default());
    // 保留调用方原本的字段 (lpDesktop / 窗口位置等), 只加我们要的.
    if !template.is_null() {
        let src = template.cast::<STARTUPINFOW>();
        // SAFETY: 由调用方保证 template 指向合法 STARTUPINFOW (见 # Safety);
        // 用 read_unaligned 是因为来源指针的对齐不受我们控制.
        startup.StartupInfo = std::ptr::read_unaligned(src);
    }
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;

    // fd 0/1/2 保持未打开: 实测 Steam 自己也没用 (cbReserved2=0).
    let mut fds = [None; FD_TABLE_LEN];
    fds[CHILD_READ_FD] = Some(child_read.as_raw_handle() as usize);
    fds[CHILD_WRITE_FD] = Some(child_write.as_raw_handle() as usize);
    let crt_block = crt_fd_block(&fds);
    startup.StartupInfo.cbReserved2 = u16::try_from(crt_block.len()).ok()?;
    startup.StartupInfo.lpReserved2 = crt_block.as_ptr().cast_mut();

    // 句柄白名单只给这两个句柄, 其余不继承.
    let inherit_handles = Box::new([
        HANDLE(child_read.as_raw_handle()),
        HANDLE(child_write.as_raw_handle()),
    ]);
    let attr_buf = build_handle_list_attributes(&mut startup, &inherit_handles)?;

    Some((
        DevToolsPipe {
            writer: our_write,
            reader: our_read,
        },
        ChildPipeLaunch {
            startup,
            _attr_buf: attr_buf,
            _inherit_handles: inherit_handles,
            _crt_block: crt_block,
            _child_read: child_read,
            _child_write: child_write,
        },
    ))
}

/// 分配并填好 PROC_THREAD_ATTRIBUTE_HANDLE_LIST, 返回承载它的缓冲.
fn build_handle_list_attributes(
    startup: &mut STARTUPINFOEXW,
    handles: &[HANDLE; 2],
) -> Option<Vec<u8>> {
    let mut size = 0usize;
    // 按约定第一次调用必然失败 (ERROR_INSUFFICIENT_BUFFER), 只为问出需要多大.
    // SAFETY: 传空列表问尺寸是这个 API 的既定用法.
    let _ = unsafe {
        InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 1, 0, &mut size)
    };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
    // SAFETY: buf 恰好是上一步问出的大小, 且在返回后仍由调用方持有.
    unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) }.ok()?;
    // SAFETY: list 已初始化; handles 是长度为 2 的数组, 由调用方保活到进程创建完成.
    unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()),
            std::mem::size_of_val(handles),
            None,
            None,
        )
    }
    .ok()?;
    startup.lpAttributeList = list;
    Some(buf)
}

fn create_pipe_pair() -> Option<(OwnedHandle, OwnedHandle)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: 两个出参都是栈上的合法 HANDLE 槽; sa 在调用期间有效.
    unsafe { CreatePipe(&mut read, &mut write, Some(&sa), 0) }.ok()?;
    // SAFETY: CreatePipe 成功返回的两个句柄都归我们所有.
    unsafe {
        Some((
            OwnedHandle::from_raw_handle(read.0),
            OwnedHandle::from_raw_handle(write.0),
        ))
    }
}

fn set_inheritable(h: &OwnedHandle, on: bool) -> Option<()> {
    // SAFETY: 句柄由 OwnedHandle 保有, 调用期间不会被关闭.
    unsafe {
        SetHandleInformation(
            HANDLE(h.as_raw_handle()),
            HANDLE_FLAG_INHERIT.0,
            if on {
                HANDLE_FLAG_INHERIT
            } else {
                HANDLE_FLAGS(0)
            },
        )
    }
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_header_is_the_fd_count() {
        let b = crt_fd_block(&[None, None, None]);
        assert_eq!(u32::from_ne_bytes(b[..4].try_into().unwrap()), 3);
    }

    #[test]
    fn block_length_matches_layout() {
        let b = crt_fd_block(&[None; FD_TABLE_LEN]);
        // 4 字节计数 + 每 fd 一个标志字节 + 每 fd 一个句柄.
        assert_eq!(
            b.len(),
            4 + FD_TABLE_LEN * (1 + std::mem::size_of::<usize>())
        );
    }

    #[test]
    fn open_slots_are_flagged_as_pipes() {
        let b = crt_fd_block(&[None, Some(0x1234)]);
        assert_eq!(b[4], 0, "未占用的 fd 不该带标志");
        assert_eq!(b[5], FOPEN | FPIPE);
    }

    #[test]
    fn unused_slots_hold_invalid_handle_not_zero() {
        let b = crt_fd_block(&[None]);
        let h = usize::from_ne_bytes(b[5..5 + std::mem::size_of::<usize>()].try_into().unwrap());
        // 0 是合法句柄值, 空槽必须写 INVALID_HANDLE_VALUE.
        assert_eq!(h, INVALID_HANDLE_VALUE.0 as usize);
        assert_ne!(h, 0);
    }

    #[test]
    fn handles_follow_the_flag_array() {
        let b = crt_fd_block(&[Some(0xAA), Some(0xBB)]);
        let off = 4 + 2;
        let sz = std::mem::size_of::<usize>();
        assert_eq!(
            usize::from_ne_bytes(b[off..off + sz].try_into().unwrap()),
            0xAA
        );
        assert_eq!(
            usize::from_ne_bytes(b[off + sz..off + 2 * sz].try_into().unwrap()),
            0xBB
        );
    }

    #[test]
    fn chromium_fds_land_in_the_right_slots() {
        let mut fds = [None; FD_TABLE_LEN];
        fds[CHILD_READ_FD] = Some(0x11);
        fds[CHILD_WRITE_FD] = Some(0x22);
        let b = crt_fd_block(&fds);
        // fd 0/1/2 未打开, 3/4 是管道.
        assert_eq!(
            &b[4..4 + FD_TABLE_LEN],
            &[0, 0, 0, FOPEN | FPIPE, FOPEN | FPIPE]
        );
    }

    #[test]
    fn pipe_pair_round_trips() {
        let (a, b) = create_pipe_pair().expect("CreatePipe");
        let pipe = DevToolsPipe {
            writer: b,
            reader: a,
        };
        pipe.send(r#"{"id":1}"#).unwrap();
        let mut buf = [0u8; 32];
        let n = pipe.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"{\"id\":1}\0");
    }
}
