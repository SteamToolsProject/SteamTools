//! 按文件压缩联机组件, 生成只含固定文件名、长度和摘要的清单.
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::{write::DeflateEncoder, Compression};
use sha2::{Digest, Sha256};

fn pack(out: &Path, key: &str, name: &str, source: &Path) -> String {
    println!("cargo:rerun-if-changed={}", source.display());
    let bytes = fs::read(source).unwrap_or_else(|e| panic!("{}: {e}", source.display()));
    assert!(bytes.starts_with(b"MZ"), "{key}: invalid binary");
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&bytes).expect("compress component");
    let compressed = encoder.finish().expect("finish component");
    let file = format!("{key}.deflate");
    fs::write(out.join(&file), compressed).expect("write component");
    let hash: [u8; 32] = Sha256::digest(&bytes).into();
    format!(
        "Component {{ name: {name}, size: {}, hash: {hash:?}, data: include_bytes!({file:?}) }},\n",
        bytes.len()
    )
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=STT_CONNECT_HELPER");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut manifest = String::from("&[\n");
    if let Some(helper) = env::var_os("STT_CONNECT_HELPER") {
        // 助手是另一个 Cargo 目标, 由构建脚本先编译并按需签名.
        manifest += &pack(
            &out,
            "helper",
            "stt_steamclient::CONNECT_HELPER_FILE_NAME",
            Path::new(&helper),
        );
        for key in ["steam_api64", "wintun"] {
            let name = format!("{key}.dll");
            let source = Path::new("../../assets").join(&name);
            manifest += &pack(&out, key, &format!("{name:?}"), &source);
        }
    } else if env::var("PROFILE").as_deref() == Ok("release") {
        panic!("missing STT_CONNECT_HELPER: build the release with pwsh tools/build-product.ps1");
    }
    // 普通 debug 构建和单测不依赖另一个 Cargo 目标, 继续支持外置助手.
    manifest += "]";
    fs::write(out.join("connect_bundle.rs"), manifest).expect("write bundle manifest");
}
