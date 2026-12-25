//! CUtlBuffer 的读写视图.
//!
//! Steam 的 IPC 消息用 CUtlBuffer 传递: 请求在 pRead, 响应在 pWrite.
//! 布局对齐 OST Structs.h: [m_pMemory ptr][m_nAllocationCount][m_nGrowSize]
//! [m_Get][m_Put][m_nOffset][m_flags][overflow fn x2].
//! 我们只读写已分配的字节, 不负责增长 (响应 buffer 由 steamclient 预分配).

/// CUtlMemory 头 + CUtlBuffer 字段里, 数据指针在偏移 0.
const MEMORY_PTR_OFFSET: usize = 0;
/// m_Get (读偏移) 在结构里的偏移: ptr(8) + allocCount(4) + growSize(4) = 16.
const GET_OFFSET: usize = 16;
/// m_Put (写偏移).
const PUT_OFFSET: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferError {
    Null,
    TooShort,
    OutOfBounds,
}

/// 只读视图: 从 buffer 基址取数据指针和读偏移.
#[derive(Debug, Clone, Copy)]
pub struct ReadView<'a> {
    data: *const u8,
    get: usize,
    end: usize,
    _marker: std::marker::PhantomData<&'a u8>,
}

// 指针仅本进程内有效, 由调用方保证生命周期.
unsafe impl Send for ReadView<'_> {}
unsafe impl Sync for ReadView<'_> {}

impl<'a> ReadView<'a> {
    /// # Safety
    /// `buffer` 须指向有效的 CUtlBuffer, 其 m_pMemory 指向至少 `end` 字节可读.
    pub unsafe fn from_buffer(buffer: *const u8, end: usize) -> Option<Self> {
        if buffer.is_null() {
            return None;
        }
        let data =
            (buffer as *const *mut u8).add(MEMORY_PTR_OFFSET / std::mem::size_of::<*mut u8>());
        let data = unsafe { *data as *const u8 };
        if data.is_null() {
            return None;
        }
        let get = unsafe { read_i32(buffer, GET_OFFSET) }?;
        let get = usize::try_from(get).ok()?;
        if get > end {
            return None;
        }
        Some(Self {
            data,
            get,
            end,
            _marker: std::marker::PhantomData,
        })
    }

    /// 剩余可读字节数.
    pub fn remaining(&self) -> usize {
        self.end.saturating_sub(self.get)
    }

    /// 读 u8.
    pub fn read_u8(&mut self) -> Option<u8> {
        if self.get >= self.end {
            return None;
        }
        let b = unsafe { *self.data.add(self.get) };
        self.get += 1;
        Some(b)
    }

    /// 读 u32 LE.
    pub fn read_u32(&mut self) -> Option<u32> {
        if self.get + 4 > self.end {
            return None;
        }
        let mut buf = [0u8; 4];
        buf.copy_from_slice(unsafe { std::slice::from_raw_parts(self.data.add(self.get), 4) });
        self.get += 4;
        Some(u32::from_le_bytes(buf))
    }

    /// 读 i32 LE.
    pub fn read_i32(&mut self) -> Option<i32> {
        Some(self.read_u32()? as i32)
    }

    /// 读 u64 LE.
    pub fn read_u64(&mut self) -> Option<u64> {
        if self.get + 8 > self.end {
            return None;
        }
        let mut buf = [0u8; 8];
        buf.copy_from_slice(unsafe { std::slice::from_raw_parts(self.data.add(self.get), 8) });
        self.get += 8;
        Some(u64::from_le_bytes(buf))
    }

    ///  peek 当前字节但不推进.
    pub fn peek_u8(&self) -> Option<u8> {
        if self.get >= self.end {
            return None;
        }
        Some(unsafe { *self.data.add(self.get) })
    }

    /// 当前读偏移.
    pub fn get(&self) -> usize {
        self.get
    }

    /// 跳到绝对偏移.
    pub fn seek(&mut self, offset: usize) -> bool {
        if offset > self.end {
            return false;
        }
        self.get = offset;
        true
    }

    /// 从数据区头部重读 (原函数消费 pRead 后游标在末尾, forge 要回到 0 重解析).
    ///
    /// # Safety
    /// `buffer` 须指向有效 CUtlBuffer; 只改本视图游标, 不写 buffer.
    pub unsafe fn from_buffer_head(buffer: *const u8, end: usize) -> Option<Self> {
        let mut view = unsafe { Self::from_buffer(buffer, end) }?;
        view.get = 0;
        Some(view)
    }
}

/// 只写视图: 从 buffer 基址取数据指针和写偏移.
#[derive(Debug, Clone, Copy)]
pub struct WriteView {
    base: *const u8,
    data: *mut u8,
    put: usize,
    end: usize,
}

unsafe impl Send for WriteView {}
unsafe impl Sync for WriteView {}

impl WriteView {
    /// # Safety
    /// `buffer` 须指向有效 CUtlBuffer, m_pMemory 指向至少 `end` 字节可写.
    pub unsafe fn from_buffer(buffer: *const u8, end: usize) -> Option<Self> {
        if buffer.is_null() {
            return None;
        }
        let data_ptr_slot = buffer as *const *mut u8;
        let data: *mut u8 = unsafe { *data_ptr_slot };
        if data.is_null() {
            return None;
        }
        let put = unsafe { read_i32(buffer, PUT_OFFSET) }?;
        let put = usize::try_from(put).ok()?;
        Some(Self {
            base: buffer,
            data,
            put,
            end,
        })
    }

    /// 剩余可写字节数.
    pub fn remaining(&self) -> usize {
        self.end.saturating_sub(self.put)
    }

    /// 写 u8.
    pub fn write_u8(&mut self, value: u8) -> bool {
        if self.put >= self.end {
            return false;
        }
        unsafe { *self.data.add(self.put) = value };
        self.put += 1;
        true
    }

    /// 写 u32 LE.
    pub fn write_u32(&mut self, value: u32) -> bool {
        if self.put + 4 > self.end {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(value.to_le_bytes().as_ptr(), self.data.add(self.put), 4);
        }
        self.put += 4;
        true
    }

    /// 写字节块.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.put + bytes.len() > self.end {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(self.put), bytes.len());
        }
        self.put += bytes.len();
        true
    }

    /// 在偏移 `offset` 处写 u32 LE (不推进 put).
    pub fn patch_u32(&self, offset: usize, value: u32) -> bool {
        if offset + 4 > self.end {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(value.to_le_bytes().as_ptr(), self.data.add(offset), 4);
        }
        true
    }

    /// 当前写偏移.
    pub fn put(&self) -> usize {
        self.put
    }

    /// 提交写偏移回 buffer 的 m_Put 字段.
    pub fn commit(&self) {
        unsafe {
            write_i32(self.base, PUT_OFFSET, self.put as i32);
        }
    }

    /// 数据区指针 (crate 内 patch 用).
    pub(crate) unsafe fn raw_data(&self) -> *mut u8 {
        self.data
    }

    /// 数据区总长 (crate 内 patch 用).
    pub(crate) unsafe fn raw_end(&self) -> usize {
        self.end
    }
}

/// 取 CUtlBuffer 已写入长度 (m_Put).
///
/// # Safety
/// `buffer` 须指向有效 CUtlBuffer.
pub unsafe fn written_len(buffer: *const u8) -> Option<usize> {
    if buffer.is_null() {
        return None;
    }
    let put = unsafe { read_i32(buffer, PUT_OFFSET) }?;
    usize::try_from(put).ok()
}

/// 设置 CUtlBuffer 已写入长度 (m_Put).
///
/// # Safety
/// `buffer` 须指向有效 CUtlBuffer.
pub unsafe fn set_written_len(buffer: *mut u8, len: usize) -> bool {
    if buffer.is_null() {
        return false;
    }
    let Ok(len) = i32::try_from(len) else {
        return false;
    };
    unsafe { write_i32(buffer, PUT_OFFSET, len) };
    true
}

/// 从 CUtlBuffer 提取 [0, put) 字节的副本 (record 摘要用).
///
/// 只给 `ipc_message::summarize_record_*` 做派生统计, 调用方不得把原始字节
/// 落日志 (票区是敏感数据). 上限 `max` 防超大拷贝.
///
/// # Safety
/// `buffer` 须指向有效 CUtlBuffer.
pub unsafe fn read_buffer_written(buffer: *const u8, max: usize) -> Vec<u8> {
    if buffer.is_null() {
        return Vec::new();
    }
    let data: *const u8 = unsafe { *(buffer as *const *mut u8) };
    if data.is_null() {
        return Vec::new();
    }
    // 读 m_Put (写偏移); dump 取 [0, put).
    let put = unsafe { read_i32(buffer, PUT_OFFSET) }.unwrap_or(0);
    let len = usize::try_from(put).unwrap_or(0).min(max);
    if len == 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
}

/// # Safety
/// `base` 须指向可读写的 i32.
unsafe fn read_i32(base: *const u8, offset: usize) -> Option<i32> {
    if base.is_null() {
        return None;
    }
    let slot = (base as *const u32).add(offset / 4);
    Some(unsafe { *slot } as i32)
}

/// # Safety
/// `base` 须指向可读写的 i32.
unsafe fn write_i32(base: *const u8, offset: usize, value: i32) {
    if base.is_null() {
        return;
    }
    let slot = (base as *mut u32).add(offset / 4);
    unsafe { *slot = value as u32 };
}

/// 测试辅助: 假 CUtlBuffer, 供 ipc 模块单测复用.
#[cfg(test)]
pub(crate) mod ipc_buffer_test_helpers {
    /// 造一个假 CUtlBuffer, 内存布局精确匹配 ReadView/WriteView 期望的偏移:
    ///   @0  mem_ptr (8B)  — 指向数据区
    ///   @8  alloc_count (4B)
    ///   @12 grow_size (4B)
    ///   @16 get (4B)
    ///   @20 put (4B)
    ///   @24 offset (4B)
    ///   @28 flags (4B)
    ///   @32 _fn1 (8B)
    ///   @40 _fn2 (8B)
    /// 数据区单独分配, mem_ptr 指向它.
    #[repr(C)]
    pub struct FakeBuffer {
        mem_ptr: *mut u8,
        alloc_count: u32,
        grow_size: u32,
        get: i32,
        put: i32,
        offset: i32,
        flags: i32,
        _fn1: usize,
        _fn2: usize,
        // 数据区所有权 (Drop 时释放); 不占 CUtlBuffer 布局内的偏移语义.
        data_box: Vec<u8>,
    }

    impl FakeBuffer {
        pub fn new(size: usize) -> Self {
            let mut data = vec![0u8; size];
            let mem_ptr = data.as_mut_ptr();
            Self {
                mem_ptr,
                alloc_count: size as u32,
                grow_size: 0,
                get: 0,
                put: 0,
                offset: 0,
                flags: 0,
                _fn1: 0,
                _fn2: 0,
                data_box: data,
            }
        }
        pub fn base(&mut self) -> *mut u8 {
            self as *mut _ as *mut u8
        }
        pub fn data(&mut self) -> *mut u8 {
            self.mem_ptr
        }
        pub fn write_bytes_at(&mut self, offset: usize, bytes: &[u8]) {
            self.data_box[offset..offset + bytes.len()].copy_from_slice(bytes);
        }
        pub fn read_u32_at(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.data_box[offset..offset + 4].try_into().unwrap())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ipc_buffer_test_helpers::FakeBuffer;
    use super::*;

    #[test]
    fn read_view_reads_u32_and_advances() {
        let mut buf = FakeBuffer::new(64);
        let data = buf.data();
        unsafe {
            std::ptr::copy_nonoverlapping([0x01, 0x02, 0x03, 0x04].as_ptr(), data, 4);
        }
        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 64) }.unwrap();
        assert_eq!(view.read_u32(), Some(0x04030201));
        assert_eq!(view.get(), 4);
        assert_eq!(view.remaining(), 60);
    }

    #[test]
    fn read_view_bounds_checked() {
        let mut buf = FakeBuffer::new(4);
        let base = buf.base();
        let mut view = unsafe { ReadView::from_buffer(base, 4) }.unwrap();
        assert_eq!(view.read_u32(), Some(0));
        assert_eq!(view.read_u32(), None); // 越界
    }

    #[test]
    fn write_view_writes_and_commits() {
        let mut buf = FakeBuffer::new(64);
        let base = buf.base();
        let mut view = unsafe { WriteView::from_buffer(base, 64) }.unwrap();
        assert!(view.write_u32(0xDEADBEEF));
        assert!(view.write_u8(0x42));
        view.commit();
        // m_Put 应更新为 5.
        assert_eq!(unsafe { read_i32(base, PUT_OFFSET) }, Some(5));
        // 数据区前 4 字节应是 DEADBEEF LE.
        let data = buf.data();
        let mut out = [0u8; 4];
        unsafe { std::ptr::copy_nonoverlapping(data, out.as_mut_ptr(), 4) };
        assert_eq!(u32::from_le_bytes(out), 0xDEADBEEF);
    }

    #[test]
    fn write_view_bounds_checked() {
        let mut buf = FakeBuffer::new(4);
        let base = buf.base();
        let mut view = unsafe { WriteView::from_buffer(base, 4) }.unwrap();
        assert!(view.write_u32(1));
        assert!(!view.write_u32(2)); // 越界
    }

    #[test]
    fn patch_u32_writes_in_place() {
        let mut buf = FakeBuffer::new(64);
        let base = buf.base();
        let view = unsafe { WriteView::from_buffer(base, 64) }.unwrap();
        assert!(view.patch_u32(8, 0x11223344));
        let data = buf.data();
        let mut out = [0u8; 4];
        unsafe { std::ptr::copy_nonoverlapping(data.add(8), out.as_mut_ptr(), 4) };
        assert_eq!(u32::from_le_bytes(out), 0x11223344);
    }
}
