//! IPC 方法表: 按 steamclient SHA 内置 funcHash / fencepost.
//!
//! funcHash 不是 FNV(方法名) (实测排除), 随 steamclient 版本变.
//! 表只覆盖已验证的 SHA; 其它 SHA 不激活 forge (降级走原生).
//! 扩 SHA = 更新 Pattern-Lab, 不私拉第三方.

/// IClientUser 接口 ID.
pub const INTERFACE_CLIENT_USER: u8 = 1;
/// IClientUtils 接口 ID.
pub const INTERFACE_CLIENT_UTILS: u8 = 4;
/// IClientNetworkingSocketsSerialized 接口 ID (P2P 调用观察用).
pub const INTERFACE_CLIENT_NETWORKING_SOCKETS_SERIALIZED: u8 = 46;

/// 一个 IPC 方法的 wire 标识.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcMethod {
    pub interface: u8,
    pub func_hash: u32,
    pub fencepost: u32,
}

/// GetAppOwnershipTicketExtendedData (IClientUser).
pub const M_GET_APP_OWNERSHIP_TICKET: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_USER,
    func_hash: 0xC7E71245,
    fencepost: 0xC8449840,
};

/// GetSteamID (IClientUser).
pub const M_GET_STEAM_ID: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_USER,
    func_hash: 0xD6FC3200,
    fencepost: 0xD7058CA5,
};

/// RequestEncryptedAppTicket (IClientUser).
pub const M_REQUEST_ENCRYPTED_APP_TICKET: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_USER,
    func_hash: 0x25D6BB1D,
    fencepost: 0x2646B663,
};

/// GetEncryptedAppTicket (IClientUser).
pub const M_GET_ENCRYPTED_APP_TICKET: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_USER,
    func_hash: 0xE0468CB4,
    fencepost: 0xE0B80200,
};

/// GetAPICallResult (IClientUtils).
pub const M_GET_API_CALL_RESULT: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_UTILS,
    func_hash: 0x2D3D3947,
    fencepost: 0x2EDF5EE6,
};

/// GetAppID (IClientUtils).
pub const M_GET_APP_ID: IpcMethod = IpcMethod {
    interface: INTERFACE_CLIENT_UTILS,
    func_hash: 0x0960_7EC4,
    fencepost: 0x0AFE_7552,
};

/// 本机已验证 SHA (52ff7a51...) 的方法集合.
///
/// 返回 None 表示该 SHA 不在表内, 调用方应降级 (不 forge).
pub fn methods_for_sha(sha256_hex: &str) -> Option<&'static [IpcMethod]> {
    const SHA_52FF: &str = "52ff7a513f8d5913a185ac8820eadb17d6e8e4144cd8fff36cc5bae6fa9d3fee";
    if !sha256_hex.eq_ignore_ascii_case(SHA_52FF) {
        return None;
    }
    Some(&[
        M_GET_APP_OWNERSHIP_TICKET,
        M_GET_STEAM_ID,
        M_REQUEST_ENCRYPTED_APP_TICKET,
        M_GET_ENCRYPTED_APP_TICKET,
        M_GET_API_CALL_RESULT,
        M_GET_APP_ID,
    ])
}

/// 按 (interface, funcHash) 查方法; fencepost 用于响应校验.
pub fn find_method(methods: &[IpcMethod], interface: u8, func_hash: u32) -> Option<IpcMethod> {
    methods
        .iter()
        .copied()
        .find(|m| m.interface == interface && m.func_hash == func_hash)
}

use std::sync::OnceLock;

/// 当前激活的方法表 (安装 hook 时按 SHA 设置).
static ACTIVE: OnceLock<&'static [IpcMethod]> = OnceLock::new();

/// 设置当前激活方法表; 重复设置忽略.
pub fn set_active_methods(methods: &'static [IpcMethod]) {
    let _ = ACTIVE.set(methods);
}

/// 取当前激活方法表; 未设置 (SHA 不在表内) 返回 None → 调用方降级.
pub fn active_methods() -> Option<&'static [IpcMethod]> {
    ACTIVE.get().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sha_returns_methods() {
        let m = methods_for_sha("52FF7A513F8D5913A185AC8820EADB17D6E8E4144CD8FFF36CC5BAE6FA9D3FEE");
        assert!(m.is_some());
        assert_eq!(m.unwrap().len(), 6);
    }

    #[test]
    fn unknown_sha_returns_none() {
        assert!(methods_for_sha(
            "0000000000000000000000000000000000000000000000000000000000000000"
        )
        .is_none());
        assert!(methods_for_sha("").is_none());
    }

    #[test]
    fn find_method_matches_interface_and_hash() {
        let methods = methods_for_sha(methods_for_sha_sha()).unwrap();
        let found = find_method(
            methods,
            INTERFACE_CLIENT_USER,
            M_GET_APP_OWNERSHIP_TICKET.func_hash,
        );
        assert_eq!(found, Some(M_GET_APP_OWNERSHIP_TICKET));
        // 错误接口不命中.
        assert_eq!(
            find_method(
                methods,
                INTERFACE_CLIENT_UTILS,
                M_GET_APP_OWNERSHIP_TICKET.func_hash
            ),
            None
        );
    }

    fn methods_for_sha_sha() -> &'static str {
        "52ff7a513f8d5913a185ac8820eadb17d6e8e4144cd8fff36cc5bae6fa9d3fee"
    }
}
