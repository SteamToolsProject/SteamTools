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

fn pack_patterns(source_root: &Path) -> String {
    println!("cargo:rerun-if-changed={}", source_root.display());
    let commit_path = source_root.join("source-commit.txt");
    println!("cargo:rerun-if-changed={}", commit_path.display());
    let commit = fs::read_to_string(&commit_path).unwrap_or_else(|e| {
        panic!(
            "pattern source has no readable source-commit.txt at {}: {e}",
            source_root.display()
        )
    });
    let commit = commit.trim();
    assert!(
        commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "pattern source has an invalid commit: {commit}"
    );

    let mut patterns = Vec::new();
    for component in ["steamclient", "steamui"] {
        let directory = source_root.join(component);
        println!("cargo:rerun-if-changed={}", directory.display());
        let entries = fs::read_dir(&directory).unwrap_or_else(|e| {
            panic!(
                "pattern source has no readable {component} directory at {}: {e}",
                directory.display()
            )
        });
        for entry in entries {
            let entry = entry.expect("read pattern bundle entry");
            let file_type = entry.file_type().expect("read pattern bundle file type");
            assert!(
                file_type.is_file(),
                "pattern bundle cannot contain non-files: {}",
                entry.path().display()
            );
            let file_name = entry.file_name();
            let file_name = file_name.to_str().expect("pattern filename must be UTF-8");
            let sha = file_name
                .strip_suffix(".toml")
                .filter(|sha| {
                    sha.len() == 64
                        && sha
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                })
                .unwrap_or_else(|| panic!("invalid pattern filename: {file_name}"));
            let path = entry.path();
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = fs::read(&path).expect("read pattern bundle file");
            assert!(!bytes.is_empty(), "empty pattern: {}", path.display());
            assert!(
                std::str::from_utf8(&bytes).is_ok(),
                "pattern is not UTF-8: {}",
                path.display()
            );
            patterns.push((component, sha.to_owned(), path, bytes.len()));
        }
    }
    assert!(
        !patterns.is_empty(),
        "pattern source contains no usable pattern files"
    );
    patterns.sort_by(|left, right| (left.0, left.1.as_str()).cmp(&(right.0, right.1.as_str())));
    let mut generated = String::from("const BUNDLED_PATTERNS: &[BundledPattern] = &[\n");
    for (component, sha, path, size) in &patterns {
        generated.push_str(&format!(
            "    BundledPattern {{ component: {component:?}, dll_sha256: {sha:?}, body: include_bytes!({:?}) }},\n",
            path.to_string_lossy()
        ));
        assert!(*size > 0);
    }
    generated.push_str("];\n");
    generated.push_str(&format!(
        "const BUNDLED_PATTERN_COMMIT: &str = {commit:?};\n"
    ));
    generated
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=STT_CONNECT_HELPER");
    println!("cargo:rerun-if-env-changed=STT_PATTERN_SOURCE");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let release_build = env::var("PROFILE").as_deref() == Ok("release");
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
    } else if release_build {
        panic!("missing STT_CONNECT_HELPER: build the release with pwsh tools/build-product.ps1");
    }
    // 普通 debug 构建和单测不依赖另一个 Cargo 目标, 继续支持外置助手.
    manifest += "]";
    fs::write(out.join("connect_bundle.rs"), manifest).expect("write bundle manifest");

    let pattern_bundle = if let Some(source) = env::var_os("STT_PATTERN_SOURCE") {
        let source = PathBuf::from(source);
        assert!(
            source.is_absolute(),
            "STT_PATTERN_SOURCE must be absolute: {}",
            source.display()
        );
        pack_patterns(&source)
    } else if release_build {
        panic!("missing STT_PATTERN_SOURCE: build the release with pwsh tools/build-product.ps1");
    } else {
        "const BUNDLED_PATTERNS: &[BundledPattern] = &[];\nconst BUNDLED_PATTERN_COMMIT: &str = \"\";\n"
            .to_owned()
    };
    fs::write(out.join("pattern_bundle.rs"), pattern_bundle)
        .expect("write pattern bundle manifest");
}
