//! Windows TUN 虚拟网卡: 动态加载 wintun.dll, 建网卡, 配地址/路由/MTU/防火墙.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use windows::core::{IUnknown, BSTR, GUID};
use windows::Win32::Foundation::VARIANT_TRUE;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_BUFFER_OVERFLOW,
    ERROR_HANDLE_EOF, ERROR_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_OBJECT_ALREADY_EXISTS,
};
use windows::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceLuidToIndex, CreateIpForwardEntry2, CreateUnicastIpAddressEntry,
    DeleteIpForwardEntry2, DeleteUnicastIpAddressEntry, FreeMibTable, GetIpForwardTable2,
    GetIpInterfaceEntry, GetUnicastIpAddressTable, InitializeIpForwardEntry,
    InitializeIpInterfaceEntry, InitializeUnicastIpAddressEntry, SetIfEntry, SetIpInterfaceEntry,
    MIB_IFROW, MIB_IF_ADMIN_STATUS_DOWN, MIB_IF_ADMIN_STATUS_UP, MIB_IPFORWARD_ROW2,
    MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW, MIB_UNICASTIPADDRESS_ROW,
    MIB_UNICASTIPADDRESS_TABLE,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW,
    NET_FW_IP_PROTOCOL_ANY, NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, MIB_IPPROTO_NETMGMT, SOCKADDR_IN, SOCKADDR_INET,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use crate::dynamic_library::DynamicLibrary;
use crate::elevate::is_elevated;

pub const WINTUN_FILE_NAME: &str = "wintun.dll";
pub const DEFAULT_ADAPTER_NAME: &str = "SteamVPN";
const TUNNEL_TYPE: &str = "SteamConnectTool";
const ADAPTER_GUID: u128 = 0xe5a3b5c9_8d7e_4f1a_b2c3_d4e5f6a7b8c9;
const SESSION_CAPACITY: u32 = 0x0040_0000;
const FIREWALL_RULE_NAME: &str = "SteamTools TUN inbound";

static WINTUN_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TunError {
    #[error("缺少 wintun.dll (steamtools/connect/wintun.dll)")]
    LibraryMissing,
    #[error("wintun.dll 缺少导出: {0}")]
    SymbolMissing(&'static str),
    #[error("配置 TUN 虚拟网卡需要管理员权限, 请在联机页选择 TUN 组网并重新启用联机工具")]
    NotElevated,
    #[error("{context} (错误码 {code})")]
    Windows { context: &'static str, code: u32 },
    #[error("虚拟网卡状态异常: {0}")]
    State(&'static str),
}

type CreateAdapterFn =
    unsafe extern "system" fn(*const u16, *const u16, *const GUID) -> *mut c_void;
type OpenAdapterFn = unsafe extern "system" fn(*const u16) -> *mut c_void;
type CloseAdapterFn = unsafe extern "system" fn(*mut c_void);
type GetAdapterLuidFn = unsafe extern "system" fn(*mut c_void, *mut NET_LUID_LH);
type StartSessionFn = unsafe extern "system" fn(*mut c_void, u32) -> *mut c_void;
type EndSessionFn = unsafe extern "system" fn(*mut c_void);
type ReceivePacketFn = unsafe extern "system" fn(*mut c_void, *mut u32) -> *mut u8;
type ReleaseReceivePacketFn = unsafe extern "system" fn(*mut c_void, *mut u8);
type AllocateSendPacketFn = unsafe extern "system" fn(*mut c_void, u32) -> *mut u8;
type SendPacketFn = unsafe extern "system" fn(*mut c_void, *mut u8);

struct WintunApi {
    _lib: DynamicLibrary,
    create_adapter: CreateAdapterFn,
    open_adapter: OpenAdapterFn,
    close_adapter: CloseAdapterFn,
    get_adapter_luid: GetAdapterLuidFn,
    start_session: StartSessionFn,
    end_session: EndSessionFn,
    receive_packet: ReceivePacketFn,
    release_receive_packet: ReleaseReceivePacketFn,
    allocate_send_packet: AllocateSendPacketFn,
    send_packet: SendPacketFn,
}

fn resolve<T: Copy>(lib: &DynamicLibrary, name: &'static str) -> Result<T, TunError> {
    let ptr = lib.symbol(name).ok_or(TunError::SymbolMissing(name))?;
    // # Safety
    // wintun.dll 导出签名与 wintun.h 一致, 指针非空.
    Ok(unsafe { std::mem::transmute_copy::<*const c_void, T>(&ptr) })
}

impl WintunApi {
    fn load() -> Result<Self, TunError> {
        let explicit = WINTUN_PATH.lock().ok().and_then(|guard| guard.clone());
        let lib = match explicit {
            Some(path) if path.is_file() => {
                DynamicLibrary::load(&path).map_err(|_| TunError::LibraryMissing)?
            }
            Some(_) => return Err(TunError::LibraryMissing),
            None => DynamicLibrary::load(Path::new(WINTUN_FILE_NAME))
                .map_err(|_| TunError::LibraryMissing)?,
        };
        Ok(Self {
            create_adapter: resolve(&lib, "WintunCreateAdapter")?,
            open_adapter: resolve(&lib, "WintunOpenAdapter")?,
            close_adapter: resolve(&lib, "WintunCloseAdapter")?,
            get_adapter_luid: resolve(&lib, "WintunGetAdapterLUID")?,
            start_session: resolve(&lib, "WintunStartSession")?,
            end_session: resolve(&lib, "WintunEndSession")?,
            receive_packet: resolve(&lib, "WintunReceivePacket")?,
            release_receive_packet: resolve(&lib, "WintunReleaseReceivePacket")?,
            allocate_send_packet: resolve(&lib, "WintunAllocateSendPacket")?,
            send_packet: resolve(&lib, "WintunSendPacket")?,
            _lib: lib,
        })
    }
}

/// 宿主指定 wintun.dll 的固定路径 (缺文件时回退默认搜索).
pub fn set_wintun_library_path(path: Option<PathBuf>) {
    if let Ok(mut slot) = WINTUN_PATH.lock() {
        *slot = path;
    }
}

/// 打开的 Wintun 虚拟网卡与读写会话.
pub struct TunDevice {
    api: WintunApi,
    adapter: usize,
    session: usize,
    luid: NET_LUID_LH,
    index: u32,
    name: String,
    configured: bool,
    configured_network: Option<(Ipv4Addr, u8)>,
}

impl TunDevice {
    pub fn open(name: &str, mtu: u32) -> Result<Self, TunError> {
        if !is_elevated() {
            return Err(TunError::NotElevated);
        }
        let api = WintunApi::load()?;
        let name = if name.trim().is_empty() {
            DEFAULT_ADAPTER_NAME
        } else {
            name
        };
        let wide_name = wide(name);
        let wide_type = wide(TUNNEL_TYPE);
        let guid = GUID::from_u128(ADAPTER_GUID);
        // # Safety
        // 参数均为 NUL 结尾的宽串, GUID 在调用期间有效.
        let mut adapter = unsafe { (api.open_adapter)(wide_name.as_ptr()) };
        if adapter.is_null() {
            adapter =
                unsafe { (api.create_adapter)(wide_name.as_ptr(), wide_type.as_ptr(), &guid) };
        }
        if adapter.is_null() {
            let err = unsafe { GetLastError() };
            if err == ERROR_ALREADY_EXISTS {
                std::thread::sleep(Duration::from_millis(100));
                adapter = unsafe { (api.open_adapter)(wide_name.as_ptr()) };
                if adapter.is_null() {
                    adapter = unsafe {
                        (api.create_adapter)(wide_name.as_ptr(), wide_type.as_ptr(), &guid)
                    };
                }
            }
        }
        if adapter.is_null() {
            let err = unsafe { GetLastError() };
            return Err(map_win_error("创建虚拟网卡失败", err.0));
        }
        let mut luid = NET_LUID_LH::default();
        // # Safety
        // adapter 有效; luid 为本栈变量.
        unsafe { (api.get_adapter_luid)(adapter, &mut luid) };
        let mut index = 0u32;
        // # Safety
        // luid 由 Wintun 填充; index 为本栈变量.
        let conv = unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) };
        if conv.0 != 0 || index == 0 {
            // # Safety
            // 关闭刚打开的适配器句柄.
            unsafe { (api.close_adapter)(adapter) };
            return Err(TunError::Windows {
                context: "解析虚拟网卡索引失败",
                code: conv.0,
            });
        }
        // # Safety
        // adapter 有效.
        let session = unsafe { (api.start_session)(adapter, SESSION_CAPACITY) };
        if session.is_null() {
            let err = unsafe { GetLastError() };
            // # Safety
            // 会话启动失败, 关闭适配器句柄.
            unsafe { (api.close_adapter)(adapter) };
            return Err(map_win_error("启动虚拟网卡会话失败", err.0));
        }
        let mut device = Self {
            api,
            adapter: adapter as usize,
            session: session as usize,
            luid,
            index,
            name: name.to_owned(),
            configured: false,
            configured_network: None,
        };
        device.set_mtu(mtu)?;
        Ok(device)
    }

    pub fn device_name(&self) -> &str {
        &self.name
    }

    pub fn is_open(&self) -> bool {
        self.adapter != 0 && self.session != 0
    }

    /// 设置虚拟 IP, 启用网卡, 加网段路由与防火墙规则.
    pub fn configure_address(&mut self, ip: Ipv4Addr, netmask: Ipv4Addr) -> Result<(), TunError> {
        if !self.is_open() {
            return Err(TunError::State("not open"));
        }
        let prefix = prefix_length(netmask)?;
        self.assign_address(ip, prefix)?;
        self.set_enabled(true)?;
        let network = ipv4_network(ip, netmask);
        self.ensure_on_link_route(network, prefix)?;
        let _ = ensure_firewall_rule(FIREWALL_RULE_NAME, ip, network, prefix);
        self.configured = true;
        self.configured_network = Some((network, prefix));
        Ok(())
    }

    /// 非阻塞读一批包 (最多 max 个); 没有包时返回 Ok.
    pub fn read_packets(&mut self, out: &mut Vec<Vec<u8>>, max: usize) -> Result<(), TunError> {
        if self.session == 0 {
            return Err(TunError::State("session closed"));
        }
        let session = self.session as *mut c_void;
        let receive = self.api.receive_packet;
        let release = self.api.release_receive_packet;
        for _ in 0..max {
            let mut size = 0u32;
            // # Safety
            // session 有效; size 为本栈变量.
            let ptr = unsafe { receive(session, &mut size) };
            if ptr.is_null() {
                // # Safety
                // 无系统调用参数; 读取线程局部错误码.
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_MORE_ITEMS || err == ERROR_HANDLE_EOF {
                    break;
                }
                return Err(map_win_error("读取虚拟网卡数据失败", err.0));
            }
            // # Safety
            // 包指针在 Release 前有效, 长度为 SDK 写回的 size.
            let packet = unsafe {
                let copy = std::slice::from_raw_parts(ptr, size as usize).to_vec();
                release(session, ptr);
                copy
            };
            if !packet.is_empty() {
                out.push(packet);
            }
        }
        Ok(())
    }

    pub fn write_packet(&mut self, packet: &[u8]) -> Result<(), TunError> {
        if self.session == 0 {
            return Err(TunError::State("session closed"));
        }
        if packet.is_empty() || packet.len() > 0xFFFF {
            return Ok(());
        }
        let session = self.session as *mut c_void;
        let allocate = self.api.allocate_send_packet;
        let send = self.api.send_packet;
        // # Safety
        // session 有效; 长度在合法范围.
        let ptr = unsafe { allocate(session, packet.len() as u32) };
        if ptr.is_null() {
            // # Safety
            // 读取线程局部错误码.
            let err = unsafe { GetLastError() };
            if err == ERROR_BUFFER_OVERFLOW {
                return Ok(());
            }
            return Err(map_win_error("写入虚拟网卡失败", err.0));
        }
        // # Safety
        // AllocateSendPacket 返回可写缓冲; SendPacket 接管释放.
        unsafe {
            std::ptr::copy_nonoverlapping(packet.as_ptr(), ptr, packet.len());
            send(session, ptr);
        }
        Ok(())
    }

    pub fn close(&mut self) {
        if self.adapter == 0 && self.session == 0 {
            return;
        }
        self.cleanup_network();
        if self.session != 0 {
            let session = self.session as *mut c_void;
            // # Safety
            // 结束自己启动的会话.
            unsafe { (self.api.end_session)(session) };
            self.session = 0;
        }
        if self.adapter != 0 {
            let adapter = self.adapter as *mut c_void;
            // # Safety
            // 关闭自己打开的适配器句柄.
            unsafe { (self.api.close_adapter)(adapter) };
            self.adapter = 0;
        }
    }

    fn cleanup_network(&mut self) {
        if self.configured {
            if let Some((network, prefix)) = self.configured_network.take() {
                self.remove_route(network, prefix);
            }
            let _ = self.clear_ipv4_addresses();
            let _ = self.set_enabled(false);
        }
        self.configured = false;
        let _ = remove_firewall_rule(FIREWALL_RULE_NAME);
    }

    fn set_mtu(&mut self, mtu: u32) -> Result<(), TunError> {
        if mtu == 0 || mtu > 65_535 {
            return Ok(());
        }
        let mut row = MIB_IPINTERFACE_ROW::default();
        // # Safety
        // 只初始化结构; 随后填入本网卡字段.
        unsafe { InitializeIpInterfaceEntry(&mut row) };
        row.Family = AF_INET;
        row.InterfaceLuid = self.luid;
        row.InterfaceIndex = self.index;
        // # Safety
        // row 已初始化且字段有效.
        let get = unsafe { GetIpInterfaceEntry(&mut row) };
        if get.0 != 0 {
            return Err(TunError::Windows {
                context: "读取网卡 MTU 失败",
                code: get.0,
            });
        }
        row.NlMtu = mtu;
        row.SitePrefixLength = 0;
        // # Safety
        // row 已由 GetIpInterfaceEntry 填充.
        let set = unsafe { SetIpInterfaceEntry(&mut row) };
        if set.0 != 0 {
            return Err(TunError::Windows {
                context: "设置网卡 MTU 失败",
                code: set.0,
            });
        }
        Ok(())
    }

    fn assign_address(&self, ip: Ipv4Addr, prefix: u8) -> Result<(), TunError> {
        self.clear_ipv4_addresses()?;
        let mut row = MIB_UNICASTIPADDRESS_ROW::default();
        // # Safety
        // 只初始化结构.
        unsafe { InitializeUnicastIpAddressEntry(&mut row) };
        row.InterfaceLuid = self.luid;
        row.InterfaceIndex = self.index;
        row.Address = sockaddr_inet(ip);
        row.OnLinkPrefixLength = prefix;
        // # Safety
        // row 字段均有效.
        let result = unsafe { CreateUnicastIpAddressEntry(&row) };
        if result.0 != 0 && result != ERROR_OBJECT_ALREADY_EXISTS {
            return Err(TunError::Windows {
                context: "设置虚拟网卡地址失败",
                code: result.0,
            });
        }
        Ok(())
    }

    fn clear_ipv4_addresses(&self) -> Result<(), TunError> {
        let mut raw: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
        // # Safety
        // 输出指针为本栈变量.
        let result = unsafe { GetUnicastIpAddressTable(AF_INET, &mut raw) };
        if result.0 != 0 {
            if result == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(TunError::Windows {
                context: "枚举网卡地址失败",
                code: result.0,
            });
        }
        let mut failed = 0u32;
        if !raw.is_null() {
            // # Safety
            // 系统分配的表在 FreeMibTable 前有效, NumEntries 与 Table 长度匹配.
            unsafe {
                let table = &*raw;
                let rows =
                    std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize);
                for row in rows {
                    if row.InterfaceLuid.Value != self.luid.Value {
                        continue;
                    }
                    let err = DeleteUnicastIpAddressEntry(row);
                    if err.0 != 0 && err != ERROR_NOT_FOUND && failed == 0 {
                        failed = err.0;
                    }
                }
                FreeMibTable(raw.cast());
            }
        }
        if failed != 0 {
            return Err(TunError::Windows {
                context: "清理旧网卡地址失败",
                code: failed,
            });
        }
        Ok(())
    }

    fn set_enabled(&self, up: bool) -> Result<(), TunError> {
        let row = MIB_IFROW {
            dwIndex: self.index,
            dwAdminStatus: if up {
                MIB_IF_ADMIN_STATUS_UP
            } else {
                MIB_IF_ADMIN_STATUS_DOWN
            },
            ..Default::default()
        };
        // # Safety
        // row 只需 index 与 admin status.
        let result = unsafe { SetIfEntry(&row) };
        if result != 0 {
            return Err(TunError::Windows {
                context: "切换虚拟网卡状态失败",
                code: result,
            });
        }
        Ok(())
    }

    fn ensure_on_link_route(&self, network: Ipv4Addr, prefix: u8) -> Result<(), TunError> {
        let mut desired = MIB_IPFORWARD_ROW2::default();
        // # Safety
        // 只初始化结构.
        unsafe { InitializeIpForwardEntry(&mut desired) };
        desired.InterfaceLuid = self.luid;
        desired.InterfaceIndex = self.index;
        desired.DestinationPrefix.Prefix = sockaddr_inet(network);
        desired.DestinationPrefix.PrefixLength = prefix;
        desired.NextHop = sockaddr_inet(Ipv4Addr::UNSPECIFIED);
        desired.SitePrefixLength = prefix;
        desired.Metric = 1;
        desired.Protocol = MIB_IPPROTO_NETMGMT;

        let mut raw: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        // # Safety
        // 输出指针为本栈变量.
        let table_result = unsafe { GetIpForwardTable2(AF_INET, &mut raw) };
        if table_result.0 != 0 {
            return Err(TunError::Windows {
                context: "枚举网卡路由失败",
                code: table_result.0,
            });
        }
        let mut exists = false;
        if !raw.is_null() {
            // # Safety
            // 系统分配的表在 FreeMibTable 前有效.
            unsafe {
                let table = &*raw;
                let rows =
                    std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize);
                for candidate in rows {
                    if candidate.InterfaceLuid.Value == desired.InterfaceLuid.Value
                        && candidate.DestinationPrefix.PrefixLength
                            == desired.DestinationPrefix.PrefixLength
                        && candidate.DestinationPrefix.Prefix.Ipv4.sin_family == AF_INET
                        && candidate.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr
                            == desired.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr
                    {
                        exists = true;
                        break;
                    }
                }
                FreeMibTable(raw.cast());
            }
        }
        if exists {
            return Ok(());
        }
        // # Safety
        // desired 字段均有效.
        let create = unsafe { CreateIpForwardEntry2(&desired) };
        if create.0 != 0 && create != ERROR_OBJECT_ALREADY_EXISTS {
            return Err(TunError::Windows {
                context: "添加虚拟网段路由失败",
                code: create.0,
            });
        }
        Ok(())
    }

    fn remove_route(&self, network: Ipv4Addr, prefix: u8) {
        let desired = sockaddr_inet(network);
        let mut raw: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        // # Safety
        // 输出指针为本栈变量.
        let result = unsafe { GetIpForwardTable2(AF_INET, &mut raw) };
        if result.0 != 0 || raw.is_null() {
            return;
        }
        let mut matched: Vec<MIB_IPFORWARD_ROW2> = Vec::new();
        // # Safety
        // 系统分配的表在 FreeMibTable 前有效.
        unsafe {
            let table = &*raw;
            let rows = std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize);
            for candidate in rows {
                if candidate.InterfaceLuid.Value == self.luid.Value
                    && candidate.DestinationPrefix.PrefixLength == prefix
                    && candidate.DestinationPrefix.Prefix.Ipv4.sin_family == AF_INET
                    && candidate.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr
                        == desired.Ipv4.sin_addr.S_un.S_addr
                {
                    matched.push(*candidate);
                }
            }
            FreeMibTable(raw.cast());
        }
        for row in matched {
            // # Safety
            // row 来自路由表, 删除失败忽略.
            unsafe {
                let _ = DeleteIpForwardEntry2(&row);
            }
        }
    }
}

impl Drop for TunDevice {
    fn drop(&mut self) {
        self.close();
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn map_win_error(context: &'static str, code: u32) -> TunError {
    if code == ERROR_ACCESS_DENIED.0 {
        TunError::NotElevated
    } else {
        TunError::Windows { context, code }
    }
}

fn prefix_length(netmask: Ipv4Addr) -> Result<u8, TunError> {
    let mask = u32::from_be_bytes(netmask.octets());
    let prefix = mask.leading_ones() as u8;
    if prefix != 32 && (mask << prefix) != 0 {
        return Err(TunError::State("netmask not contiguous"));
    }
    Ok(prefix)
}

fn ipv4_network(ip: Ipv4Addr, netmask: Ipv4Addr) -> Ipv4Addr {
    let ip = u32::from_be_bytes(ip.octets());
    let mask = u32::from_be_bytes(netmask.octets());
    Ipv4Addr::from(ip & mask)
}

fn sockaddr_inet(ip: Ipv4Addr) -> SOCKADDR_INET {
    SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(ip.octets()),
                },
            },
            sin_zero: [0; 8],
        },
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn enter() -> Option<Self> {
        // # Safety
        // 初始化本线程 COM; 失败仅放弃防火墙规则.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self {
                should_uninit: true,
            })
        } else if hr.0 == 0x8001_0106u32 as i32 {
            Some(Self {
                should_uninit: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // # Safety
            // 与自己成功的 CoInitializeEx 配对.
            unsafe { CoUninitialize() };
        }
    }
}

fn ensure_firewall_rule(name: &str, local_ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let Some(_guard) = ComGuard::enter() else {
        return false;
    };
    // # Safety
    // COM 已初始化; 参数与 GUID 均有效.
    unsafe {
        let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(
            &NetFwPolicy2,
            None::<&IUnknown>,
            CLSCTX_INPROC_SERVER,
        ) else {
            return false;
        };
        let Ok(rules) = policy.Rules() else {
            return false;
        };
        let bname = BSTR::from(name);
        let _ = rules.Remove(&bname);
        let Ok(rule) =
            CoCreateInstance::<_, INetFwRule>(&NetFwRule, None::<&IUnknown>, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let configured = (|| -> windows::core::Result<()> {
            rule.SetName(&bname)?;
            rule.SetProtocol(NET_FW_IP_PROTOCOL_ANY.0)?;
            rule.SetDirection(NET_FW_RULE_DIR_IN)?;
            rule.SetAction(NET_FW_ACTION_ALLOW)?;
            rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
            rule.SetLocalAddresses(&BSTR::from(local_ip.to_string()))?;
            rule.SetRemoteAddresses(&BSTR::from(format!("{network}/{prefix}")))?;
            rule.SetEnabled(VARIANT_TRUE)?;
            rules.Add(&rule)?;
            Ok(())
        })();
        configured.is_ok()
    }
}

fn remove_firewall_rule(name: &str) -> bool {
    let Some(_guard) = ComGuard::enter() else {
        return false;
    };
    // # Safety
    // COM 已初始化; 参数与 GUID 均有效.
    unsafe {
        let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(
            &NetFwPolicy2,
            None::<&IUnknown>,
            CLSCTX_INPROC_SERVER,
        ) else {
            return false;
        };
        let Ok(rules) = policy.Rules() else {
            return false;
        };
        rules.Remove(&BSTR::from(name)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netmask_prefix_and_network_math() {
        let mask: Ipv4Addr = "255.0.0.0".parse().unwrap();
        assert_eq!(prefix_length(mask).unwrap(), 8);
        let full: Ipv4Addr = "255.255.255.255".parse().unwrap();
        assert_eq!(prefix_length(full).unwrap(), 32);
        assert!(prefix_length("255.0.255.0".parse().unwrap()).is_err());
        let network = ipv4_network("10.12.34.56".parse().unwrap(), mask);
        assert_eq!(network, "10.0.0.0".parse::<Ipv4Addr>().unwrap());
    }

    #[test]
    fn access_denied_maps_to_not_elevated() {
        assert_eq!(
            map_win_error("创建虚拟网卡失败", ERROR_ACCESS_DENIED.0),
            TunError::NotElevated
        );
        assert!(matches!(
            map_win_error("x", 5 + 1),
            TunError::Windows { code: 6, .. }
        ));
    }

    #[test]
    fn elevation_probe_is_callable() {
        let _ = is_elevated();
    }

    #[test]
    fn bundled_wintun_resolves_all_symbols() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/wintun.dll");
        if !path.is_file() {
            return;
        }
        set_wintun_library_path(Some(path));
        let loaded = WintunApi::load();
        set_wintun_library_path(None);
        assert!(loaded.is_ok(), "wintun load failed: {:?}", loaded.err());
    }

    #[test]
    fn open_without_admin_reports_not_elevated() {
        if is_elevated() {
            return;
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/wintun.dll");
        set_wintun_library_path(Some(path));
        let result = TunDevice::open(DEFAULT_ADAPTER_NAME, 1400).err();
        set_wintun_library_path(None);
        assert_eq!(result, Some(TunError::NotElevated));
    }
}
