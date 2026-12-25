//! 其他进程的只读探测: 镜像路径, 创建时间, 模块列表, 环境变量.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HANDLE, MAX_PATH, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT,
    MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, GetProcessTimes, IsWow64Process, IsWow64Process2,
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, LPTHREAD_START_ROUTINE,
    PROCESS_ACCESS_RIGHTS, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// 单进程环境块读取上限.
const MAX_ENVIRONMENT_BYTES: usize = 64 * 1024;
const STATUS_SUCCESS: i32 = 0;
const PROCESS_INFO_BASIC: u32 = 0;
const PROCESS_INFO_WOW64: u32 = 26;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessModuleInfo {
    pub path: PathBuf,
    pub size: u32,
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        let handle = unsafe { OpenProcess(access, false, pid) }.ok()?;
        if handle.0.is_null() {
            return None;
        }
        Some(Self(handle))
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// 进程创建时间 (FILETIME 计数); 失败返回 None.
pub fn process_creation_time(pid: u32) -> Option<u64> {
    let handle = OwnedHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

/// 进程主模块的完整路径.
pub fn process_image_path(pid: u32) -> Option<PathBuf> {
    let handle = OwnedHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    for capacity in [MAX_PATH as usize, 32_768] {
        let mut buffer = vec![0u16; capacity];
        let mut size = capacity as u32;
        let result = unsafe {
            QueryFullProcessImageNameW(
                handle.0,
                windows::Win32::System::Threading::PROCESS_NAME_FORMAT(0),
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            )
        };
        if result.is_ok() {
            buffer.truncate(size as usize);
            return Some(PathBuf::from(String::from_utf16_lossy(&buffer)));
        }
    }
    None
}

/// 枚举指定进程已加载的模块; 失败返回空表.
pub fn process_modules(pid: u32) -> Vec<ProcessModuleInfo> {
    if pid == 0 {
        return Vec::new();
    }
    let snapshot =
        match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) } {
            Ok(handle) => OwnedHandle(handle),
            Err(_) => return Vec::new(),
        };
    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Module32FirstW(snapshot.0, &mut entry) }.is_err() {
        return Vec::new();
    }
    let mut modules = Vec::new();
    loop {
        let end = entry
            .szExePath
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExePath.len());
        if end > 0 {
            modules.push(ProcessModuleInfo {
                path: PathBuf::from(String::from_utf16_lossy(&entry.szExePath[..end])),
                size: entry.modBaseSize,
            });
        }
        if unsafe { Module32NextW(snapshot.0, &mut entry) }.is_err() {
            break;
        }
    }
    modules
}

/// 读指定进程的环境变量 (按名匹配, 大小写不敏感).
pub fn process_env_var(pid: u32, name: &str) -> Option<String> {
    if pid == 0 || name.is_empty() {
        return None;
    }
    let access = PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_VM_READ.0);
    let handle = OwnedHandle::open(pid, access)?;
    let block = read_environment_block(handle.0)?;
    find_env_var(&block, name)
}

#[repr(C)]
struct ProcessBasicInformation {
    exit_status: i32,
    peb_base_address: *mut c_void,
    affinity_mask: usize,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

type NtQueryInformationProcessFn =
    unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;

fn nt_query_information_process() -> Option<NtQueryInformationProcessFn> {
    let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
    let proc = unsafe { GetProcAddress(ntdll, windows::core::s!("NtQueryInformationProcess")) }?;
    // # Safety
    // NtQueryInformationProcess 的签名固定为 5 参数 NTAPI.
    Some(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryInformationProcessFn>(
            proc,
        )
    })
}

fn read_environment_block(process: HANDLE) -> Option<Vec<u16>> {
    let env_address =
        query_wow64_environment(process).or_else(|| query_native_environment(process))?;
    read_environment_at(process, env_address)
}

fn query_native_environment(process: HANDLE) -> Option<usize> {
    let query = nt_query_information_process()?;
    let mut info = ProcessBasicInformation {
        exit_status: 0,
        peb_base_address: std::ptr::null_mut(),
        affinity_mask: 0,
        base_priority: 0,
        unique_process_id: 0,
        inherited_from_unique_process_id: 0,
    };
    let status = unsafe {
        query(
            process,
            PROCESS_INFO_BASIC,
            (&mut info as *mut ProcessBasicInformation).cast(),
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != STATUS_SUCCESS || info.peb_base_address.is_null() {
        return None;
    }
    let peb = info.peb_base_address as usize;
    let parameters = read_remote_usize(process, peb.checked_add(0x20)?)?;
    if parameters == 0 {
        return None;
    }
    let environment = read_remote_usize(process, parameters.checked_add(0x80)?)?;
    (environment != 0).then_some(environment)
}

fn query_wow64_environment(process: HANDLE) -> Option<usize> {
    let query = nt_query_information_process()?;
    let mut peb32: usize = 0;
    let status = unsafe {
        query(
            process,
            PROCESS_INFO_WOW64,
            (&mut peb32 as *mut usize).cast(),
            std::mem::size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != STATUS_SUCCESS || peb32 == 0 {
        return None;
    }
    let parameters32 = read_remote_u32(process, peb32.checked_add(0x10)?)? as usize;
    if parameters32 == 0 {
        return None;
    }
    let environment32 = read_remote_u32(process, parameters32.checked_add(0x48)?)?;
    (environment32 != 0).then_some(environment32 as usize)
}

fn read_remote_usize(process: HANDLE, address: usize) -> Option<usize> {
    let mut value = [0u8; std::mem::size_of::<usize>()];
    read_remote(process, address, &mut value).then(|| usize::from_ne_bytes(value))
}

fn read_remote_u32(process: HANDLE, address: usize) -> Option<u32> {
    let mut value = [0u8; 4];
    read_remote(process, address, &mut value).then(|| u32::from_ne_bytes(value))
}

fn read_remote(process: HANDLE, address: usize, buffer: &mut [u8]) -> bool {
    if address == 0 || buffer.is_empty() {
        return false;
    }
    let mut read = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            process,
            address as *const c_void,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            Some(&mut read),
        )
    };
    ok.is_ok() && read == buffer.len()
}

fn read_environment_at(process: HANDLE, address: usize) -> Option<Vec<u16>> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let written = unsafe {
        VirtualQueryEx(
            process,
            Some(address as *const c_void),
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written == 0 || info.RegionSize == 0 {
        return None;
    }
    let base = info.BaseAddress as usize;
    if address < base {
        return None;
    }
    let offset = address - base;
    if offset >= info.RegionSize {
        return None;
    }
    let readable = (info.RegionSize - offset).min(MAX_ENVIRONMENT_BYTES);
    let mut bytes = vec![0u8; readable];
    let mut got = 0usize;
    let result = unsafe {
        ReadProcessMemory(
            process,
            address as *const c_void,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            Some(&mut got),
        )
    };
    if result.is_err() || got < 4 {
        return None;
    }
    bytes.truncate(got);
    let (pairs, _) = bytes.as_chunks::<2>();
    let mut chars: Vec<u16> = pairs.iter().map(|pair| u16::from_ne_bytes(*pair)).collect();
    // 环境块以空串 (双 NUL) 结束.
    let end = chars
        .windows(2)
        .position(|pair| pair[0] == 0 && pair[1] == 0)?;
    chars.truncate(end + 2);
    Some(chars)
}

fn find_env_var(block: &[u16], name: &str) -> Option<String> {
    let needle: Vec<u16> = name.encode_utf16().collect();
    let mut offset = 0usize;
    while offset < block.len() && block[offset] != 0 {
        let end = block[offset..]
            .iter()
            .position(|&c| c == 0)
            .map(|pos| offset + pos)?;
        let entry = &block[offset..end];
        if entry.len() > needle.len()
            && entry[..needle.len()]
                .iter()
                .zip(&needle)
                .all(|(a, b)| ascii_lower_u16(*a) == ascii_lower_u16(*b))
            && entry[needle.len()] == u16::from(b'=')
        {
            return Some(String::from_utf16_lossy(&entry[needle.len() + 1..]));
        }
        offset = end + 1;
    }
    None
}

fn ascii_lower_u16(value: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&value) {
        value + 32
    } else {
        value
    }
}

/// 目标进程架构.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessArch {
    X64,
    X86,
    Unknown,
}

impl ProcessArch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::X86 => "x86",
            Self::Unknown => "unknown",
        }
    }
}

/// 探测目标进程架构; 失败返回 Unknown.
pub fn process_arch(pid: u32) -> ProcessArch {
    let Some(handle) = OwnedHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
        return ProcessArch::Unknown;
    };
    let mut process_machine = IMAGE_FILE_MACHINE::default();
    let mut native_machine = IMAGE_FILE_MACHINE::default();
    // # Safety
    // handle 有效, 输出指针指向栈上变量.
    if unsafe { IsWow64Process2(handle.0, &mut process_machine, Some(&mut native_machine)) }.is_ok()
    {
        let machine = if process_machine == IMAGE_FILE_MACHINE_UNKNOWN {
            native_machine
        } else {
            process_machine
        };
        return match machine {
            IMAGE_FILE_MACHINE_AMD64 => ProcessArch::X64,
            IMAGE_FILE_MACHINE_I386 => ProcessArch::X86,
            _ => ProcessArch::Unknown,
        };
    }
    // 旧系统回退: 64 位系统上 WOW64 进程即 32 位.
    let mut wow64 = BOOL(0);
    // # Safety
    // handle 有效, 输出指针指向栈上变量.
    if unsafe { IsWow64Process(handle.0, &mut wow64) }.is_err() {
        return ProcessArch::Unknown;
    }
    if wow64.as_bool() {
        ProcessArch::X86
    } else {
        ProcessArch::X64
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InjectError {
    #[error("invalid pid")]
    InvalidPid,
    #[error("invalid library path")]
    InvalidPath,
    #[error("open process failed")]
    OpenFailed,
    #[error("allocate remote memory failed")]
    AllocFailed,
    #[error("write remote memory failed")]
    WriteFailed,
    #[error("create remote thread failed")]
    ThreadFailed,
    #[error("remote thread timed out")]
    Timeout,
    #[error("LoadLibraryW returned 0")]
    LoadFailed,
}

/// 远程线程 LoadLibraryW 注入; 失败不重试.
pub fn inject_library(pid: u32, library: &Path) -> Result<(), InjectError> {
    if pid == 0 {
        return Err(InjectError::InvalidPid);
    }
    let wide: Vec<u16> = library
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if wide.len() <= 1 || wide.len() > 32_768 {
        return Err(InjectError::InvalidPath);
    }
    let access = PROCESS_ACCESS_RIGHTS(
        PROCESS_CREATE_THREAD.0
            | PROCESS_QUERY_INFORMATION.0
            | PROCESS_VM_OPERATION.0
            | PROCESS_VM_WRITE.0,
    );
    let handle = OwnedHandle::open(pid, access).ok_or(InjectError::OpenFailed)?;
    let bytes = wide.len() * std::mem::size_of::<u16>();
    // # Safety
    // handle 有 PROCESS_VM_OPERATION 权限.
    let remote = unsafe {
        VirtualAllocEx(
            handle.0,
            None,
            bytes,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote.is_null() {
        return Err(InjectError::AllocFailed);
    }
    let result = inject_into_remote(handle.0, remote, &wide, bytes);
    // # Safety
    // remote 由本函数 VirtualAllocEx 分配.
    let _ = unsafe { VirtualFreeEx(handle.0, remote, 0, MEM_RELEASE) };
    result
}

fn inject_into_remote(
    process: HANDLE,
    remote: *mut c_void,
    wide: &[u16],
    bytes: usize,
) -> Result<(), InjectError> {
    let mut written = 0usize;
    // # Safety
    // remote 可写且长度足够.
    unsafe {
        WriteProcessMemory(
            process,
            remote,
            wide.as_ptr().cast(),
            bytes,
            Some(&mut written),
        )
    }
    .map_err(|_| InjectError::WriteFailed)?;
    if written != bytes {
        return Err(InjectError::WriteFailed);
    }
    // # Safety
    // kernel32 常驻, 符号名固定.
    let kernel32 =
        unsafe { GetModuleHandleW(w!("kernel32.dll")) }.map_err(|_| InjectError::ThreadFailed)?;
    // # Safety
    // kernel32 句柄有效.
    let load_library = unsafe { GetProcAddress(kernel32, windows::core::s!("LoadLibraryW")) }
        .ok_or(InjectError::ThreadFailed)?;
    // # Safety
    // LoadLibraryW 签名与线程入口兼容 (单指针参数, 返回 u32 截断).
    let start: LPTHREAD_START_ROUTINE = Some(unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(*mut c_void) -> u32,
        >(load_library)
    });
    // # Safety
    // process 有 PROCESS_CREATE_THREAD 权限, remote 指向已写入的路径.
    let thread =
        unsafe { CreateRemoteThread(process, None, 0, start, Some(remote.cast_const()), 0, None) }
            .map_err(|_| InjectError::ThreadFailed)?;
    let thread = OwnedHandle(thread);
    // # Safety
    // thread 句柄有效.
    let wait = unsafe { WaitForSingleObject(thread.0, 5_000) };
    if wait != WAIT_OBJECT_0 {
        return Err(InjectError::Timeout);
    }
    let mut exit_code = 0u32;
    // # Safety
    // thread 句柄有效, 输出指针指向栈上变量.
    unsafe { GetExitCodeThread(thread.0, &mut exit_code) }
        .map_err(|_| InjectError::ThreadFailed)?;
    if exit_code == 0 {
        return Err(InjectError::LoadFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_env_var_case_insensitively() {
        let mut block: Vec<u16> = "SteamAppId=480\0Path=C:\\x\0\0".encode_utf16().collect();
        assert_eq!(find_env_var(&block, "steamappid").as_deref(), Some("480"));
        assert_eq!(find_env_var(&block, "Path").as_deref(), Some("C:\\x"));
        assert_eq!(find_env_var(&block, "Missing"), None);
        block.clear();
        assert_eq!(find_env_var(&block, "Path"), None);
    }

    #[test]
    fn inspects_current_process() {
        let pid = std::process::id();
        assert!(process_creation_time(pid).is_some_and(|value| value != 0));
        assert!(process_image_path(pid).is_some());
        assert!(!process_modules(pid).is_empty());
    }

    #[test]
    fn reads_current_process_environment() {
        let pid = std::process::id();
        let path = process_env_var(pid, "PATH");
        assert!(path.is_some_and(|value| !value.is_empty()));
    }

    #[test]
    fn detects_current_process_arch() {
        let arch = process_arch(std::process::id());
        assert!(matches!(arch, ProcessArch::X64 | ProcessArch::X86));
        assert_eq!(process_arch(0), ProcessArch::Unknown);
    }

    #[test]
    fn inject_rejects_invalid_inputs() {
        assert_eq!(
            inject_library(0, Path::new("x.dll")),
            Err(InjectError::InvalidPid)
        );
        assert_eq!(
            inject_library(std::process::id(), Path::new("")),
            Err(InjectError::InvalidPath)
        );
    }
}
