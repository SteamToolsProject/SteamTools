// 给联机辅助进程写入版本资源, 供资源管理器等读取文件描述.
// 版本资源、安装文件名和签名描述共用名称. 未签名时 UAC 可能直接显示文件名.
// 纯 Rust 生成 .res (RT_VERSION), 不依赖 rc.exe 或额外 crate.

use std::path::PathBuf;

const HELPER_NAME: &str = "SteamTools 联机组网";

fn pad4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

fn utf16z(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn version_node(
    key: &str,
    value: &[u8],
    value_len: u16,
    wtype: u16,
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&value_len.to_le_bytes());
    buf.extend_from_slice(&wtype.to_le_bytes());
    buf.extend_from_slice(&utf16z(key));
    pad4(&mut buf);
    buf.extend_from_slice(value);
    if !children.is_empty() {
        pad4(&mut buf);
        for (index, child) in children.iter().enumerate() {
            if index > 0 {
                pad4(&mut buf);
            }
            buf.extend_from_slice(child);
        }
    }
    let len = buf.len() as u16;
    buf[0..2].copy_from_slice(&len.to_le_bytes());
    buf
}

fn string_entry(key: &str, value: &str) -> Vec<u8> {
    let value_bytes = utf16z(value);
    let value_len = (value_bytes.len() / 2) as u16;
    version_node(key, &value_bytes, value_len, 1, &[])
}

fn fixed_file_info(version: &str) -> Vec<u8> {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    let ms = ((major as u32) << 16) | minor as u32;
    let ls = ((patch as u32) << 16) | build as u32;
    let mut out = Vec::with_capacity(52);
    for value in [
        0xFEEF_04BDu32,
        0x0001_0000,
        ms,
        ls,
        ms,
        ls,
        0x3F,
        0,
        0x0004_0004,
        1,
        0,
        0,
        0,
    ] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn string_table(lang_key: &str, version: &str) -> Vec<u8> {
    let strings = vec![
        string_entry("CompanyName", "SteamTools"),
        string_entry("FileDescription", HELPER_NAME),
        string_entry("FileVersion", version),
        string_entry("InternalName", "stt-connect-helper"),
        string_entry("LegalCopyright", "SteamTools"),
        string_entry("OriginalFilename", &format!("{HELPER_NAME}.exe")),
        string_entry("ProductName", "SteamTools"),
        string_entry("ProductVersion", version),
        string_entry("Comments", "提供 TCP 转发和 TUN 虚拟网卡组网"),
    ];
    version_node(lang_key, &[], 0, 1, &strings)
}

fn build_version_info(version: &str) -> Vec<u8> {
    // 同一描述写进 en-US, zh-CN, 语言中性三张表, 兼容按不同语言查询版本信息的调用方.
    let tables = vec![
        string_table("040904b0", version),
        string_table("080404b0", version),
        string_table("000004b0", version),
    ];
    let string_info = version_node("StringFileInfo", &[], 0, 1, &tables);
    let mut translation = Vec::new();
    for (lang, codepage) in [(0x0409u16, 0x04B0u16), (0x0804, 0x04B0), (0x0000, 0x04B0)] {
        translation.extend_from_slice(&lang.to_le_bytes());
        translation.extend_from_slice(&codepage.to_le_bytes());
    }
    let var = version_node(
        "Translation",
        &translation,
        translation.len() as u16,
        0,
        &[],
    );
    let var_info = version_node("VarFileInfo", &[], 0, 1, &[var]);
    let fixed = fixed_file_info(version);
    version_node(
        "VS_VERSION_INFO",
        &fixed,
        fixed.len() as u16,
        0,
        &[string_info, var_info],
    )
}

fn res_entry(type_id: u16, name_id: u16, data: &[u8], lang: u16) -> Vec<u8> {
    let mut header = Vec::with_capacity(32);
    header.extend_from_slice(&(data.len() as u32).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&0xFFFFu16.to_le_bytes());
    header.extend_from_slice(&type_id.to_le_bytes());
    header.extend_from_slice(&0xFFFFu16.to_le_bytes());
    header.extend_from_slice(&name_id.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&0x0030u16.to_le_bytes());
    header.extend_from_slice(&lang.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    let header_size = header.len() as u32;
    header[4..8].copy_from_slice(&header_size.to_le_bytes());
    let mut out = header;
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// rc.exe 生成的 .res 开头带一个空条目, 链接器按同样布局解析.
fn null_entry() -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=STT_CONNECT_HELPER_FILE_NAME={HELPER_NAME}.exe");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let data = build_version_info(&version);
    let mut res = null_entry();
    res.extend_from_slice(&res_entry(16, 1, &data, 0x0409));
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let path = out_dir.join("stt-connect-helper.res");
    std::fs::write(&path, res).expect("write version resource");
    println!(
        "cargo:rustc-link-arg-bin=stt-connect-helper={}",
        path.display()
    );
}
