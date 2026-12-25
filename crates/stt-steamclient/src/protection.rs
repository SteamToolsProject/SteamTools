//! Denuvo 保护特征识别 (纯字节/文件分块扫描, 不碰进程内存).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 高版本 Denuvo 入口点特征: mov rcx, "DODENUVO".
pub const OEP_PATTERN: [u8; 10] = [0x48, 0xB9, b'D', b'O', b'D', b'E', b'N', b'U', b'V', b'O'];
const LEGACY_SECTIONS: [&str; 5] = [".arch", ".srdata", ".xpdata", ".xdata", ".xtls"];
const LEGACY_STRING: &[u8] = b"DENUVO";
const PROTECTOR_BLOB_MIN_BYTES: u32 = 4 * 1024 * 1024;
const PROTECTOR_BLOB_ENTROPY: f64 = 6.0;
const ENTROPY_SAMPLE_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
const FILE_SCAN_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const HEADER_PROBE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetectionMethod {
    #[default]
    None,
    LegacySectionString,
    OepPattern,
    ProtectedBlobSection,
}

impl DetectionMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::LegacySectionString => "LegacySectionString",
            Self::OepPattern => "OepPattern",
            Self::ProtectedBlobSection => "ProtectedBlobSection",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProtectionScan {
    pub denuvo: bool,
    pub method: DetectionMethod,
    pub section_name: String,
    pub entry_point_rva: u32,
    pub match_raw_offset: usize,
    pub match_rva: u32,
}

struct Section {
    name: String,
    virtual_address: u32,
    virtual_size: u32,
    raw_offset: u32,
    raw_size: u32,
    characteristics: u32,
}

impl Section {
    fn is_executable(&self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_EXECUTE != 0
    }

    fn is_writable(&self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_WRITE != 0
    }

    fn raw_end(&self) -> Option<usize> {
        (self.raw_offset as usize).checked_add(self.raw_size as usize)
    }

    fn contains_rva(&self, rva: u32) -> bool {
        if rva < self.virtual_address {
            return false;
        }
        let span = self.virtual_size.max(self.raw_size);
        u64::from(rva) < u64::from(self.virtual_address) + u64::from(span)
    }
}

struct PeHeader {
    entry_point_rva: u32,
    sections: Vec<Section>,
}

impl PeHeader {
    fn raw_to_rva(&self, raw_offset: usize) -> Option<u32> {
        self.sections.iter().find_map(|section| {
            let start = section.raw_offset as usize;
            let end = start.checked_add(section.raw_size as usize)?;
            if raw_offset >= start && raw_offset < end {
                let delta = u32::try_from(raw_offset - start).ok()?;
                section.virtual_address.checked_add(delta)
            } else {
                None
            }
        })
    }

    fn has_legacy_section(&self) -> bool {
        self.sections
            .iter()
            .any(|section| LEGACY_SECTIONS.contains(&section.name.as_str()))
    }

    fn legacy_section_name(&self) -> Option<&str> {
        self.sections
            .iter()
            .find(|section| LEGACY_SECTIONS.contains(&section.name.as_str()))
            .map(|section| section.name.as_str())
    }
}

/// 扫描整个模块字节 (PE 文件或映射内容), 返回首个命中的保护特征.
pub fn scan_protection_bytes(bytes: &[u8]) -> ProtectionScan {
    let Some(header) = parse_pe_header(bytes) else {
        return ProtectionScan::default();
    };
    if let Some(scan) = try_oep_pattern(bytes, &header) {
        return scan;
    }
    if let Some(scan) = try_legacy_section_string(bytes, &header) {
        return scan;
    }
    if let Some(scan) = try_protected_blob_section(bytes, &header) {
        return scan;
    }
    ProtectionScan::default()
}

/// 从磁盘文件分块扫描, 避免把上百 MB 的模块整体读进内存; 读失败或非 PE 返回 None.
pub fn scan_protection_file(path: &Path) -> Option<ProtectionScan> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 0x40 {
        return None;
    }
    let header = read_pe_header(&mut file, file_len)?;
    if let Some(scan) = try_oep_pattern_file(&mut file, &header) {
        return Some(scan);
    }
    if let Some(scan) = try_legacy_section_string_file(&mut file, file_len, &header) {
        return Some(scan);
    }
    if let Some(scan) = try_protected_blob_section_file(&mut file, &header) {
        return Some(scan);
    }
    Some(ProtectionScan::default())
}

fn read_pe_header(file: &mut File, file_len: u64) -> Option<PeHeader> {
    let probe = file_len.min(HEADER_PROBE_BYTES) as usize;
    let mut buf = vec![0u8; probe];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut buf).ok()?;
    parse_pe_header(&buf)
}

fn read_file_range(file: &mut File, offset: u64, len: u64) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; usize::try_from(len).ok()?];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// 在文件 [start, start + size) 分块找特征; 返回文件绝对偏移.
fn find_in_file(file: &mut File, start: u64, size: u64, pattern: &[u8]) -> Option<usize> {
    if pattern.is_empty() || size < pattern.len() as u64 {
        return None;
    }
    let mut offset = 0u64;
    let mut carry: Vec<u8> = Vec::new();
    while offset < size {
        let to_read = ((size - offset) as usize).min(FILE_SCAN_CHUNK_BYTES);
        let chunk = read_file_range(file, start + offset, to_read as u64)?;
        let mut window = Vec::with_capacity(carry.len() + chunk.len());
        window.extend_from_slice(&carry);
        window.extend_from_slice(&chunk);
        if let Some(local) = find_bytes(&window, pattern) {
            let abs = offset
                .checked_sub(carry.len() as u64)?
                .checked_add(local as u64)?;
            return usize::try_from(start.checked_add(abs)?).ok();
        }
        let keep = pattern.len().saturating_sub(1).min(window.len());
        carry = window[window.len() - keep..].to_vec();
        offset += to_read as u64;
    }
    None
}

fn try_oep_pattern_file(file: &mut File, header: &PeHeader) -> Option<ProtectionScan> {
    let oep = header.entry_point_rva;
    if oep == 0 {
        return None;
    }
    let section = header.sections.iter().find(|s| s.contains_rva(oep))?;
    if section.raw_size == 0 {
        return None;
    }
    let match_raw_offset = find_in_file(
        file,
        u64::from(section.raw_offset),
        u64::from(section.raw_size),
        &OEP_PATTERN,
    )?;
    let local = match_raw_offset.checked_sub(section.raw_offset as usize)?;
    Some(ProtectionScan {
        denuvo: true,
        method: DetectionMethod::OepPattern,
        section_name: section.name.clone(),
        entry_point_rva: oep,
        match_raw_offset,
        match_rva: section
            .virtual_address
            .saturating_add(u32::try_from(local).unwrap_or(u32::MAX)),
    })
}

fn try_legacy_section_string_file(
    file: &mut File,
    file_len: u64,
    header: &PeHeader,
) -> Option<ProtectionScan> {
    let section_name = header.legacy_section_name()?.to_owned();
    let match_raw_offset = find_in_file(file, 0, file_len, LEGACY_STRING)?;
    Some(ProtectionScan {
        denuvo: true,
        method: DetectionMethod::LegacySectionString,
        section_name,
        entry_point_rva: header.entry_point_rva,
        match_raw_offset,
        match_rva: header.raw_to_rva(match_raw_offset).unwrap_or(0),
    })
}

fn try_protected_blob_section_file(file: &mut File, header: &PeHeader) -> Option<ProtectionScan> {
    let has_legacy = header.has_legacy_section();
    for section in &header.sections {
        if !(section.is_executable() && section.is_writable()) {
            continue;
        }
        if section.raw_size < PROTECTOR_BLOB_MIN_BYTES {
            continue;
        }
        let sample_len = usize::try_from(section.raw_size)
            .unwrap_or(usize::MAX)
            .min(ENTROPY_SAMPLE_BYTES);
        let Some(sample) = read_file_range(file, u64::from(section.raw_offset), sample_len as u64)
        else {
            continue;
        };
        let high_entropy = section_entropy(&sample) >= PROTECTOR_BLOB_ENTROPY;
        if !high_entropy && !has_legacy {
            continue;
        }
        return Some(ProtectionScan {
            denuvo: true,
            method: DetectionMethod::ProtectedBlobSection,
            section_name: section.name.clone(),
            entry_point_rva: header.entry_point_rva,
            match_raw_offset: section.raw_offset as usize,
            match_rva: section.virtual_address,
        });
    }
    None
}

fn try_oep_pattern(bytes: &[u8], header: &PeHeader) -> Option<ProtectionScan> {
    let oep = header.entry_point_rva;
    if oep == 0 {
        return None;
    }
    let section = header.sections.iter().find(|s| s.contains_rva(oep))?;
    if section.raw_size == 0 {
        return None;
    }
    let start = section.raw_offset as usize;
    let end = section.raw_end()?;
    let slice = bytes.get(start..end)?;
    let local = find_bytes(slice, &OEP_PATTERN)?;
    Some(ProtectionScan {
        denuvo: true,
        method: DetectionMethod::OepPattern,
        section_name: section.name.clone(),
        entry_point_rva: oep,
        match_raw_offset: start + local,
        match_rva: section
            .virtual_address
            .saturating_add(u32::try_from(local).unwrap_or(u32::MAX)),
    })
}

fn try_legacy_section_string(bytes: &[u8], header: &PeHeader) -> Option<ProtectionScan> {
    let section_name = header.legacy_section_name()?.to_owned();
    let match_raw_offset = find_bytes(bytes, LEGACY_STRING)?;
    Some(ProtectionScan {
        denuvo: true,
        method: DetectionMethod::LegacySectionString,
        section_name,
        entry_point_rva: header.entry_point_rva,
        match_raw_offset,
        match_rva: header.raw_to_rva(match_raw_offset).unwrap_or(0),
    })
}

fn try_protected_blob_section(bytes: &[u8], header: &PeHeader) -> Option<ProtectionScan> {
    let has_legacy = header.has_legacy_section();
    for section in &header.sections {
        if !(section.is_executable() && section.is_writable()) {
            continue;
        }
        if section.raw_size < PROTECTOR_BLOB_MIN_BYTES {
            continue;
        }
        let start = section.raw_offset as usize;
        let end = section.raw_end()?;
        let Some(raw) = bytes.get(start..end) else {
            continue;
        };
        let sample = &raw[..raw.len().min(ENTROPY_SAMPLE_BYTES)];
        let high_entropy = section_entropy(sample) >= PROTECTOR_BLOB_ENTROPY;
        if !high_entropy && !has_legacy {
            continue;
        }
        return Some(ProtectionScan {
            denuvo: true,
            method: DetectionMethod::ProtectedBlobSection,
            section_name: section.name.clone(),
            entry_point_rva: header.entry_point_rva,
            match_raw_offset: start,
            match_rva: section.virtual_address,
        });
    }
    None
}

fn parse_pe_header(bytes: &[u8]) -> Option<PeHeader> {
    if bytes.len() < 0x40 || &bytes[..2] != b"MZ" {
        return None;
    }
    let pe_offset = read_u32(bytes, 0x3c)? as usize;
    if bytes.get(pe_offset..pe_offset.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let coff = pe_offset.checked_add(4)?;
    let section_count = read_u16(bytes, coff + 2)? as usize;
    let optional_size = read_u16(bytes, coff + 16)? as usize;
    if section_count == 0 || section_count > 96 || optional_size < 20 {
        return None;
    }
    let optional = coff.checked_add(20)?;
    let magic = read_u16(bytes, optional)?;
    if magic != 0x10b && magic != 0x20b {
        return None;
    }
    let entry_point_rva = read_u32(bytes, optional + 16)?;
    let table = optional.checked_add(optional_size)?;
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let offset = table.checked_add(index.checked_mul(40)?)?;
        let header = bytes.get(offset..offset.checked_add(40)?)?;
        let name_end = header[..8].iter().position(|&b| b == 0).unwrap_or(8);
        let name = String::from_utf8_lossy(&header[..name_end]).into_owned();
        sections.push(Section {
            name,
            virtual_size: read_u32(header, 8).unwrap_or(0),
            virtual_address: read_u32(header, 12)?,
            raw_size: read_u32(header, 16)?,
            raw_offset: read_u32(header, 20)?,
            characteristics: read_u32(header, 36)?,
        });
    }
    Some(PeHeader {
        entry_point_rva,
        sections,
    })
}

fn section_entropy(sample: &[u8]) -> f64 {
    if sample.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &byte in sample {
        counts[byte as usize] += 1;
    }
    let total = sample.len() as f64;
    counts
        .iter()
        .filter(|&&count| count > 0)
        .map(|&count| {
            let probability = f64::from(count) / total;
            -probability * probability.log2()
        })
        .sum()
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestSection<'a> {
        name: &'a str,
        virtual_address: u32,
        virtual_size: u32,
        raw_offset: usize,
        raw_size: usize,
        characteristics: u32,
        data: Vec<u8>,
    }

    fn synthetic_pe(entry_point_rva: u32, sections: &[TestSection<'_>]) -> Vec<u8> {
        let pe_offset = 0x80usize;
        let optional = pe_offset + 24;
        let optional_size = 0xf0usize;
        let table = optional + optional_size;
        let mut len = table + sections.len() * 40;
        for section in sections {
            len = len.max(section.raw_offset + section.raw_size);
        }
        let mut bytes = vec![0u8; len];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
        bytes[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
        bytes[pe_offset + 6..pe_offset + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        bytes[pe_offset + 20..pe_offset + 22]
            .copy_from_slice(&(optional_size as u16).to_le_bytes());
        bytes[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes[optional + 16..optional + 20].copy_from_slice(&entry_point_rva.to_le_bytes());
        for (index, section) in sections.iter().enumerate() {
            let header = table + index * 40;
            let name = section.name.as_bytes();
            bytes[header..header + name.len().min(8)].copy_from_slice(&name[..name.len().min(8)]);
            bytes[header + 8..header + 12].copy_from_slice(&section.virtual_size.to_le_bytes());
            bytes[header + 12..header + 16].copy_from_slice(&section.virtual_address.to_le_bytes());
            bytes[header + 16..header + 20]
                .copy_from_slice(&(section.raw_size as u32).to_le_bytes());
            bytes[header + 20..header + 24]
                .copy_from_slice(&(section.raw_offset as u32).to_le_bytes());
            bytes[header + 36..header + 40].copy_from_slice(&section.characteristics.to_le_bytes());
            let end = section.raw_offset + section.raw_size.min(section.data.len());
            bytes[section.raw_offset..end]
                .copy_from_slice(&section.data[..section.raw_size.min(section.data.len())]);
        }
        bytes
    }

    fn plain_section<'a>(
        name: &'a str,
        virtual_address: u32,
        raw_offset: usize,
        raw_size: usize,
        characteristics: u32,
    ) -> TestSection<'a> {
        TestSection {
            name,
            virtual_address,
            virtual_size: raw_size as u32,
            raw_offset,
            raw_size,
            characteristics,
            data: Vec::new(),
        }
    }

    #[test]
    fn oep_pattern_in_entry_section_is_detected() {
        let mut section = plain_section(".text", 0x1000, 0x400, 0x200, IMAGE_SCN_MEM_EXECUTE);
        section.data = vec![0u8; 0x200];
        section.data[0x20..0x2a].copy_from_slice(&OEP_PATTERN);
        let pe = synthetic_pe(0x1000, &[section]);
        let scan = scan_protection_bytes(&pe);
        assert!(scan.denuvo);
        assert_eq!(scan.method, DetectionMethod::OepPattern);
        assert_eq!(scan.match_raw_offset, 0x420);
        assert_eq!(scan.match_rva, 0x1020);
        assert_eq!(scan.section_name, ".text");
    }

    #[test]
    fn legacy_section_with_denuvo_string_is_detected() {
        let mut section = plain_section(".xtls", 0x2000, 0x400, 0x200, 0);
        section.data = vec![0u8; 0x200];
        section.data[0x30..0x36].copy_from_slice(LEGACY_STRING);
        let pe = synthetic_pe(0x2000, &[section]);
        let scan = scan_protection_bytes(&pe);
        assert!(scan.denuvo);
        assert_eq!(scan.method, DetectionMethod::LegacySectionString);
        assert_eq!(scan.section_name, ".xtls");
        assert_eq!(scan.match_raw_offset, 0x430);
        assert_eq!(scan.match_rva, 0x2030);
    }

    #[test]
    fn small_legacy_section_without_string_is_not_detected() {
        let pe = synthetic_pe(0x1000, &[plain_section(".arch", 0x1000, 0x400, 0x200, 0)]);
        assert!(!scan_protection_bytes(&pe).denuvo);
    }

    #[test]
    fn large_rwx_high_entropy_section_is_detected() {
        let raw_size = PROTECTOR_BLOB_MIN_BYTES as usize + 0x1000;
        let mut data = vec![0u8; raw_size];
        let mut state = 0x1234_5678u32;
        for byte in &mut data {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = (state & 0xff) as u8;
        }
        let section = TestSection {
            name: ".sdata",
            virtual_address: 0x1000,
            virtual_size: raw_size as u32,
            raw_offset: 0x400,
            raw_size,
            characteristics: IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_WRITE,
            data,
        };
        let pe = synthetic_pe(0x1000, &[section]);
        let scan = scan_protection_bytes(&pe);
        assert!(scan.denuvo);
        assert_eq!(scan.method, DetectionMethod::ProtectedBlobSection);
        assert_eq!(scan.section_name, ".sdata");
        assert_eq!(scan.match_raw_offset, 0x400);
    }

    #[test]
    fn large_rwx_low_entropy_section_without_legacy_name_is_not_detected() {
        let raw_size = PROTECTOR_BLOB_MIN_BYTES as usize + 0x1000;
        let section = TestSection {
            name: ".data",
            virtual_address: 0x1000,
            virtual_size: raw_size as u32,
            raw_offset: 0x400,
            raw_size,
            characteristics: IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_WRITE,
            data: vec![0u8; raw_size],
        };
        let pe = synthetic_pe(0x1000, &[section]);
        assert!(!scan_protection_bytes(&pe).denuvo);
    }

    #[test]
    fn invalid_pe_is_not_detected() {
        assert!(!scan_protection_bytes(b"").denuvo);
        assert!(!scan_protection_bytes(b"MZ").denuvo);
        let mut broken = vec![0u8; 0x100];
        broken[..2].copy_from_slice(b"MZ");
        broken[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        assert!(!scan_protection_bytes(&broken).denuvo);
    }

    #[test]
    fn file_scan_matches_byte_scan() {
        use std::io::Write;
        let mut section = plain_section(".text", 0x1000, 0x400, 0x200, IMAGE_SCN_MEM_EXECUTE);
        section.data = vec![0u8; 0x200];
        section.data[0x20..0x2a].copy_from_slice(&OEP_PATTERN);
        let pe = synthetic_pe(0x1000, &[section]);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&pe).unwrap();
        let scan = scan_protection_file(file.path()).unwrap();
        assert!(scan.denuvo);
        assert_eq!(scan.method, DetectionMethod::OepPattern);
        assert_eq!(scan.match_raw_offset, 0x420);
        assert_eq!(scan.match_rva, 0x1020);
    }
}
