//! 当前 steamclient 样本的符号验证.

use std::ffi::c_void;

use stt_metadata::{ByteSig, PatternStore};
use stt_platform::{module_info, ModuleInfo};

#[derive(Debug, thiserror::Error)]
pub(crate) enum VerifiedSymbolError {
    #[error("steamclient64.dll 尚未加载")]
    ModuleNotLoaded,
    #[error("{0} pattern 不存在")]
    PatternMissing(&'static str),
    #[error("{0} 缺少有效 RVA")]
    RvaMissing(&'static str),
    #[error("{0} 缺少入口签名")]
    SignatureMissing(&'static str),
    #[error("{0} 入口签名无效")]
    SignatureInvalid(&'static str),
    #[error("{0} RVA 越界")]
    RvaOutOfBounds(&'static str),
    #[error("{0} 入口签名不匹配")]
    SignatureMismatch(&'static str),
}

pub(crate) fn resolve_verified_symbol(
    patterns: &PatternStore,
    symbol: &'static str,
) -> Result<*mut c_void, VerifiedSymbolError> {
    resolve_verified_symbol_in(patterns, "steamclient64.dll", "steamclient", symbol)
}

/// 按 pattern 找符号: RVA 处比对入口签名, 签名对不上就不用这个地址.
pub(crate) fn resolve_verified_symbol_in(
    patterns: &PatternStore,
    module: &str,
    component: &str,
    symbol: &'static str,
) -> Result<*mut c_void, VerifiedSymbolError> {
    let info = module_info(module).ok_or(VerifiedSymbolError::ModuleNotLoaded)?;
    resolve_verified_in_info(patterns, component, symbol, info)
}

pub(crate) fn resolve_verified_in_info(
    patterns: &PatternStore,
    component: &str,
    symbol: &'static str,
    info: ModuleInfo,
) -> Result<*mut c_void, VerifiedSymbolError> {
    let entry = patterns
        .map(component)
        .and_then(|map| map.get_by_name(symbol))
        .ok_or(VerifiedSymbolError::PatternMissing(symbol))?;
    let signature = entry
        .sig
        .as_deref()
        .ok_or(VerifiedSymbolError::SignatureMissing(symbol))?;
    let signature =
        ByteSig::parse(signature).map_err(|_| VerifiedSymbolError::SignatureInvalid(symbol))?;

    let rva = entry.rva.and_then(|value| usize::try_from(value).ok());
    if let Some(rva) = rva {
        if let Some(end) = rva.checked_add(signature.bytes.len()) {
            if end <= info.size {
                // # Safety: module_info 已确认映像范围, rva 和 end 都在范围内.
                let prologue = unsafe {
                    std::slice::from_raw_parts(
                        (info.base as *const u8).add(rva),
                        signature.bytes.len(),
                    )
                };
                if signature.find_in(prologue) != Some(0) {
                    return Err(VerifiedSymbolError::SignatureMismatch(symbol));
                }
                // # Safety: 模块已加载, RVA 在映像内, 入口签名已比对通过.
                return Ok(unsafe { (info.base as *mut u8).add(rva).cast::<c_void>() });
            }
        }
    }

    // RVA 缺失或越界时按入口签名扫整映像.
    // # Safety: info 来自 module_info, 已映射.
    let image = unsafe { stt_platform::read_module_bytes(info) };
    if let Some(offset) = signature.find_in(&image) {
        // # Safety: offset 落在刚读出的映像内.
        return Ok(unsafe { (info.base as *mut u8).add(offset).cast::<c_void>() });
    }
    if rva.is_none() {
        Err(VerifiedSymbolError::RvaMissing(symbol))
    } else {
        Err(VerifiedSymbolError::RvaOutOfBounds(symbol))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stt_metadata::fnv1a32_str;

    fn store_with(sig: &str, rva: &str) -> PatternStore {
        let hash = fnv1a32_str("DemoFunc");
        let text =
            format!("[0x{hash:08X}]\nname = \"DemoFunc\"\nrva = \"{rva}\"\nsig = \"{sig}\"\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.toml");
        std::fs::write(&path, text).unwrap();
        let mut store = PatternStore::new();
        store.load_file("steamclient", &path).unwrap();
        store
    }

    fn info_over(buffer: &[u8]) -> ModuleInfo {
        ModuleInfo {
            base: buffer.as_ptr() as *mut c_void,
            size: buffer.len(),
        }
    }

    #[test]
    fn matching_signature_at_rva_resolves() {
        let store = store_with("48 89 5C 24 10", "0x10");
        let mut image = vec![0u8; 0x40];
        image[0x10..0x15].copy_from_slice(&[0x48, 0x89, 0x5C, 0x24, 0x10]);
        let addr =
            resolve_verified_in_info(&store, "steamclient", "DemoFunc", info_over(&image)).unwrap();
        assert_eq!(addr as usize, image.as_ptr() as usize + 0x10);
    }

    #[test]
    fn mismatched_signature_is_rejected() {
        let store = store_with("48 89 5C 24 10", "0x10");
        let image = vec![0xCCu8; 0x40];
        let err = resolve_verified_in_info(&store, "steamclient", "DemoFunc", info_over(&image))
            .unwrap_err();
        assert!(matches!(
            err,
            VerifiedSymbolError::SignatureMismatch("DemoFunc")
        ));
    }

    #[test]
    fn missing_signature_is_rejected() {
        let hash = fnv1a32_str("DemoFunc");
        let text = format!("[0x{hash:08X}]\nname = \"DemoFunc\"\nrva = \"0x10\"\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.toml");
        std::fs::write(&path, text).unwrap();
        let mut store = PatternStore::new();
        store.load_file("steamclient", &path).unwrap();
        let image = vec![0u8; 0x40];
        let err = resolve_verified_in_info(&store, "steamclient", "DemoFunc", info_over(&image))
            .unwrap_err();
        assert!(matches!(
            err,
            VerifiedSymbolError::SignatureMissing("DemoFunc")
        ));
    }

    #[test]
    fn missing_rva_falls_back_to_signature_scan() {
        let store = store_with("48 89 5C 24 10", "0x0");
        let mut image = vec![0u8; 0x40];
        image[0x20..0x25].copy_from_slice(&[0x48, 0x89, 0x5C, 0x24, 0x10]);
        let addr =
            resolve_verified_in_info(&store, "steamclient", "DemoFunc", info_over(&image)).unwrap();
        assert_eq!(addr as usize, image.as_ptr() as usize + 0x20);
    }
}
