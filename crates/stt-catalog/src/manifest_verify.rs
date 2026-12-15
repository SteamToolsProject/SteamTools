//! depot manifest blob 解析与 key 验证.
//!
//! 格式对照 SteamKit2 DepotManifest: 小端分段 (magic + 长度 + protobuf),
//! 文件名可加密 (base64, AES-256). 本模块只读解析, 不改 blob.

use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes256;
use stt_core::DepotId;

const MAGIC_PAYLOAD: u32 = 0x71F6_17D0;
const MAGIC_METADATA: u32 = 0x1F48_12BE;
const MAGIC_SIGNATURE: u32 = 0x1B81_B817;
const MAGIC_END: u32 = 0x32C4_15AB;

/// blob 里读到的 manifest 元信息.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestInfo {
    pub depot_id: DepotId,
    pub manifest_gid: u64,
    pub filenames_encrypted: bool,
    /// 压缩后总大小, 即 appinfo 里的 download size.
    pub cb_disk_compressed: u64,
    /// 用给定 key 成功解密文件名时为 true; 文件名未加密时无法验证, 为 false.
    pub key_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestVerifyError {
    #[error("manifest 字节太短")]
    TooShort,
    #[error("manifest 段 magic 未知: {0:#010x}")]
    UnknownMagic(u32),
    #[error("manifest 段越界")]
    OutOfBounds,
    #[error("manifest 缺 payload 或 metadata 段")]
    MissingSection,
    #[error("manifest 元数据与预期不符")]
    Mismatch,
    #[error("manifest protobuf 无效")]
    InvalidProtobuf,
}

/// 解析 blob 并核对 depot/gid; 给了 key 时再试解密第一个文件名.
pub fn verify_manifest_blob(
    depot_id: DepotId,
    manifest_gid: u64,
    key_hex: Option<&str>,
    bytes: &[u8],
) -> Result<ManifestInfo, ManifestVerifyError> {
    let (payload, metadata) = parse_sections(bytes)?;
    let meta = parse_metadata(metadata)?;
    if meta.depot_id != depot_id || meta.gid != manifest_gid {
        return Err(ManifestVerifyError::Mismatch);
    }
    let key_verified = if meta.filenames_encrypted {
        match key_hex.and_then(decode_key_hex) {
            Some(key) => first_filename(payload)
                .and_then(|name| decrypt_filename(&key, &name))
                .is_some(),
            None => false,
        }
    } else {
        false
    };
    Ok(ManifestInfo {
        depot_id: meta.depot_id,
        manifest_gid: meta.gid,
        filenames_encrypted: meta.filenames_encrypted,
        cb_disk_compressed: meta.cb_disk_compressed,
        key_verified,
    })
}

fn parse_sections(bytes: &[u8]) -> Result<(&[u8], &[u8]), ManifestVerifyError> {
    let mut payload: Option<&[u8]> = None;
    let mut metadata: Option<&[u8]> = None;
    let mut pos = 0usize;
    loop {
        if pos + 4 > bytes.len() {
            return Err(ManifestVerifyError::TooShort);
        }
        let magic = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
        pos += 4;
        if magic == MAGIC_END {
            break;
        }
        if magic != MAGIC_PAYLOAD && magic != MAGIC_METADATA && magic != MAGIC_SIGNATURE {
            return Err(ManifestVerifyError::UnknownMagic(magic));
        }
        if pos + 4 > bytes.len() {
            return Err(ManifestVerifyError::TooShort);
        }
        let len = i32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
        pos += 4;
        if len < 0 || pos + len as usize > bytes.len() {
            return Err(ManifestVerifyError::OutOfBounds);
        }
        let section = &bytes[pos..pos + len as usize];
        pos += len as usize;
        match magic {
            MAGIC_PAYLOAD => payload = Some(section),
            MAGIC_METADATA => metadata = Some(section),
            _ => {}
        }
    }
    match (payload, metadata) {
        (Some(p), Some(m)) => Ok((p, m)),
        _ => Err(ManifestVerifyError::MissingSection),
    }
}

struct Metadata {
    depot_id: DepotId,
    gid: u64,
    filenames_encrypted: bool,
    cb_disk_compressed: u64,
}

fn parse_metadata(buf: &[u8]) -> Result<Metadata, ManifestVerifyError> {
    let mut meta = Metadata {
        depot_id: 0,
        gid: 0,
        filenames_encrypted: false,
        cb_disk_compressed: 0,
    };
    let mut reader = Reader::new(buf);
    while reader.pos < buf.len() {
        let (field, wire) = reader.tag().ok_or(ManifestVerifyError::InvalidProtobuf)?;
        match (field, wire) {
            (1, 0) => {
                meta.depot_id = reader
                    .varint()
                    .ok_or(ManifestVerifyError::InvalidProtobuf)?
                    as u32
            }
            (2, 0) => {
                meta.gid = reader
                    .varint()
                    .ok_or(ManifestVerifyError::InvalidProtobuf)?
            }
            (4, 0) => {
                meta.filenames_encrypted = reader
                    .varint()
                    .ok_or(ManifestVerifyError::InvalidProtobuf)?
                    != 0
            }
            (6, 0) => {
                meta.cb_disk_compressed = reader
                    .varint()
                    .ok_or(ManifestVerifyError::InvalidProtobuf)?
            }
            _ => reader
                .skip(wire)
                .ok_or(ManifestVerifyError::InvalidProtobuf)?,
        }
    }
    Ok(meta)
}

/// 取 payload 里第一个非空文件名 (加密时是 base64 串).
fn first_filename(payload: &[u8]) -> Option<String> {
    let mut reader = Reader::new(payload);
    while reader.pos < payload.len() {
        let (field, wire) = reader.tag()?;
        if field == 1 && wire == 2 {
            let mapping = reader.len_delim()?;
            if let Some(name) = mapping_filename(mapping) {
                if !name.is_empty() {
                    return Some(name);
                }
            }
        } else {
            reader.skip(wire)?;
        }
    }
    None
}

fn mapping_filename(mapping: &[u8]) -> Option<String> {
    let mut reader = Reader::new(mapping);
    while reader.pos < mapping.len() {
        let (field, wire) = reader.tag()?;
        if field == 1 && wire == 2 {
            let raw = reader.len_delim()?;
            return String::from_utf8(raw.to_vec()).ok();
        }
        reader.skip(wire)?;
    }
    None
}

/// 文件名解密: base64 解码后, 首块 ECB 解出 IV, 其余 CBC 解密并去 PKCS7 padding.
fn decrypt_filename(key: &[u8; 32], encoded: &str) -> Option<String> {
    let decoded = base64_decode(encoded)?;
    if decoded.len() < 32 || !decoded.len().is_multiple_of(16) {
        return None;
    }
    let cipher = Aes256::new_from_slice(key).ok()?;
    let mut iv_block = aes_block(&decoded[..16]);
    cipher.decrypt_block(&mut iv_block);
    let iv: [u8; 16] = iv_block.into();
    let mut plain = cbc_decrypt(&cipher, &iv, &decoded[16..])?;
    pkcs7_unpad(&mut plain)?;
    if plain.last() == Some(&0) {
        plain.pop();
    }
    if plain.is_empty() {
        return None;
    }
    String::from_utf8(plain).ok()
}

fn cbc_decrypt(cipher: &Aes256, iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.as_chunks::<16>().0 {
        let mut block = aes_block(chunk);
        cipher.decrypt_block(&mut block);
        for (i, b) in block.iter().enumerate() {
            out.push(b ^ prev[i]);
        }
        prev.copy_from_slice(chunk);
    }
    Some(out)
}

fn pkcs7_unpad(data: &mut Vec<u8>) -> Option<()> {
    let pad = *data.last()? as usize;
    if pad == 0 || pad > 16 || pad > data.len() {
        return None;
    }
    if data[data.len() - pad..].iter().any(|&b| b as usize != pad) {
        return None;
    }
    data.truncate(data.len() - pad);
    Some(())
}

fn aes_block(bytes: &[u8]) -> aes::cipher::Block<Aes256> {
    let mut block = aes::cipher::Block::<Aes256>::default();
    block.copy_from_slice(&bytes[..16]);
    block
}

fn decode_key_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for i in 0..32 {
        key[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let pad = chunk.iter().filter(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && chunk[..4 - pad].contains(&b'=')) {
            return None;
        }
        let mut acc: u32 = 0;
        for &b in &chunk[..4 - pad] {
            acc = (acc << 6) | val(b)?;
        }
        acc <<= 6 * pad;
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn varint(&mut self) -> Option<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = *self.buf.get(self.pos)?;
            self.pos += 1;
            result |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return Some(result);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
    }

    fn tag(&mut self) -> Option<(u32, u32)> {
        let v = self.varint()?;
        let field = (v >> 3) as u32;
        let wire = (v & 7) as u32;
        if field == 0 {
            return None;
        }
        Some((field, wire))
    }

    fn len_delim(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.varint()?).ok()?;
        let end = self.pos.checked_add(len)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn skip(&mut self, wire: u32) -> Option<()> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => {
                if self.pos + 8 > self.buf.len() {
                    return None;
                }
                self.pos += 8;
            }
            2 => {
                self.len_delim()?;
            }
            5 => {
                if self.pos + 4 > self.buf.len() {
                    return None;
                }
                self.pos += 4;
            }
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit};

    fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn field_varint(field: u32, v: u64, out: &mut Vec<u8>) {
        enc_varint((field as u64) << 3, out);
        enc_varint(v, out);
    }

    fn field_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
        enc_varint(((field as u64) << 3) | 2, out);
        enc_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn pkcs7_pad(data: &[u8]) -> Vec<u8> {
        let pad = 16 - data.len() % 16;
        let mut out = data.to_vec();
        out.extend(std::iter::repeat_n(pad as u8, pad));
        out
    }

    fn cbc_encrypt(key: &[u8; 32], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let cipher = Aes256::new_from_slice(key).unwrap();
        let mut out = Vec::with_capacity(data.len());
        let mut prev = *iv;
        for chunk in data.as_chunks::<16>().0 {
            let mut block = aes_block(chunk);
            for (i, b) in block.iter_mut().enumerate() {
                *b ^= prev[i];
            }
            cipher.encrypt_block(&mut block);
            out.extend_from_slice(&block);
            prev.copy_from_slice(&block);
        }
        out
    }

    fn encrypt_filename(key: &[u8; 32], plain: &str) -> String {
        let cipher = Aes256::new_from_slice(key).unwrap();
        let iv = [7u8; 16];
        let mut iv_block = aes_block(&iv);
        cipher.encrypt_block(&mut iv_block);
        let mut plain_bytes = plain.as_bytes().to_vec();
        plain_bytes.push(0);
        let ciphertext = cbc_encrypt(key, &iv, &pkcs7_pad(&plain_bytes));
        let mut raw = iv_block.to_vec();
        raw.extend_from_slice(&ciphertext);
        base64_encode(&raw)
    }

    fn base64_encode(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let mut acc: u32 = 0;
            for &b in chunk {
                acc = (acc << 8) | b as u32;
            }
            acc <<= 8 * (3 - chunk.len());
            for i in 0..4 {
                if i < chunk.len() + 1 {
                    out.push(ALPHABET[(acc >> (18 - 6 * i)) as usize & 63] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub(crate) fn build_manifest(
        key: &[u8; 32],
        depot: DepotId,
        gid: u64,
        encrypted: bool,
    ) -> Vec<u8> {
        let filename = if encrypted {
            encrypt_filename(key, "game/bin/win64/game.exe")
        } else {
            "game/bin/win64/game.exe".to_owned()
        };
        let mut mapping = Vec::new();
        field_bytes(1, filename.as_bytes(), &mut mapping);
        field_varint(2, 12345, &mut mapping);
        let mut payload = Vec::new();
        field_bytes(1, &mapping, &mut payload);

        let mut metadata = Vec::new();
        field_varint(1, depot as u64, &mut metadata);
        field_varint(2, gid, &mut metadata);
        field_varint(4, u64::from(encrypted), &mut metadata);
        field_varint(6, 999, &mut metadata);

        let mut out = Vec::new();
        for (magic, section) in [(MAGIC_PAYLOAD, &payload), (MAGIC_METADATA, &metadata)] {
            out.extend_from_slice(&magic.to_le_bytes());
            out.extend_from_slice(&(section.len() as i32).to_le_bytes());
            out.extend_from_slice(section);
        }
        out.extend_from_slice(&MAGIC_END.to_le_bytes());
        out
    }

    const KEY: [u8; 32] = [0x2a; 32];

    #[test]
    fn verifies_key_gid_and_size_from_blob() {
        let blob = build_manifest(&KEY, 440, 111, true);
        let key_hex = hex_encode(&KEY);
        let info = verify_manifest_blob(440, 111, Some(&key_hex), &blob).unwrap();
        assert_eq!(info.depot_id, 440);
        assert_eq!(info.manifest_gid, 111);
        assert!(info.filenames_encrypted);
        assert_eq!(info.cb_disk_compressed, 999);
        assert!(info.key_verified);
    }

    #[test]
    fn wrong_key_fails_filename_decrypt_but_metadata_still_parses() {
        let blob = build_manifest(&KEY, 440, 111, true);
        let wrong = hex_encode(&[0x11; 32]);
        let info = verify_manifest_blob(440, 111, Some(&wrong), &blob).unwrap();
        assert!(!info.key_verified);
    }

    #[test]
    fn unencrypted_filenames_cannot_verify_key() {
        let blob = build_manifest(&KEY, 440, 111, false);
        let key_hex = hex_encode(&KEY);
        let info = verify_manifest_blob(440, 111, Some(&key_hex), &blob).unwrap();
        assert!(!info.filenames_encrypted);
        assert!(!info.key_verified);
    }

    #[test]
    fn gid_mismatch_is_rejected() {
        let blob = build_manifest(&KEY, 440, 111, true);
        let err = verify_manifest_blob(440, 222, None, &blob).unwrap_err();
        assert_eq!(err, ManifestVerifyError::Mismatch);
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(verify_manifest_blob(1, 2, None, b"not a manifest").is_err());
        assert!(verify_manifest_blob(1, 2, None, &[]).is_err());
    }

    fn hex_encode(bytes: &[u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
