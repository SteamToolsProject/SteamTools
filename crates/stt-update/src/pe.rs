//! 替换前检查 PE: 架构、DLL 标志、loader 导出与 forwarder.

use std::collections::HashSet;

use crate::component::{ComponentKind, ComponentSpec};
use crate::error::UpdateError;

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_DLL: u16 = 0x2000;
const PE32_PLUS_MAGIC: u16 = 0x20b;
const MAX_EXPORT_NAMES: usize = 4096;

fn invalid(name: &str, reason: impl Into<String>) -> UpdateError {
    UpdateError::InvalidPe {
        name: name.to_owned(),
        reason: reason.into(),
    }
}

fn read_u16(bytes: &[u8], offset: usize, name: &str) -> Result<u16, UpdateError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| invalid(name, "truncated u16"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize, name: &str) -> Result<u32, UpdateError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid(name, "truncated u32"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_pointer: u32,
}

fn parse_sections(
    bytes: &[u8],
    sections_offset: usize,
    count: usize,
    name: &str,
) -> Result<Vec<Section>, UpdateError> {
    let mut sections = Vec::with_capacity(count.min(64));
    for index in 0..count.min(64) {
        let base = sections_offset
            .checked_add(index * 40)
            .ok_or_else(|| invalid(name, "section table overflow"))?;
        if base + 40 > bytes.len() {
            return Err(invalid(name, "truncated section table"));
        }
        sections.push(Section {
            virtual_size: read_u32(bytes, base + 8, name)?,
            virtual_address: read_u32(bytes, base + 12, name)?,
            raw_size: read_u32(bytes, base + 16, name)?,
            raw_pointer: read_u32(bytes, base + 20, name)?,
        });
    }
    Ok(sections)
}

fn rva_to_offset(sections: &[Section], rva: u32) -> Option<usize> {
    for section in sections {
        let span = section.virtual_size.max(section.raw_size);
        let end = section.virtual_address.checked_add(span)?;
        if rva >= section.virtual_address && rva < end {
            let delta = rva - section.virtual_address;
            if delta >= section.raw_size {
                return None;
            }
            return Some(section.raw_pointer as usize + delta as usize);
        }
    }
    None
}

fn read_cstr(bytes: &[u8], offset: usize, name: &str) -> Result<String, UpdateError> {
    let tail = bytes
        .get(offset..)
        .ok_or_else(|| invalid(name, "name RVA out of range"))?;
    let end = tail
        .iter()
        .take(256)
        .position(|&b| b == 0)
        .ok_or_else(|| invalid(name, "unterminated export name"))?;
    Ok(String::from_utf8_lossy(&tail[..end]).into_owned())
}

struct Exports {
    names: HashSet<String>,
    count: usize,
    has_forwarder: bool,
}

fn parse_exports(
    bytes: &[u8],
    sections: &[Section],
    export_rva: u32,
    export_size: u32,
    name: &str,
) -> Result<Exports, UpdateError> {
    if export_rva == 0 || export_size == 0 {
        return Err(invalid(name, "missing export directory"));
    }
    let export_offset = rva_to_offset(sections, export_rva)
        .ok_or_else(|| invalid(name, "export directory RVA unmapped"))?;
    let function_count = read_u32(bytes, export_offset + 20, name)? as usize;
    let name_count = read_u32(bytes, export_offset + 24, name)? as usize;
    if name_count > MAX_EXPORT_NAMES || function_count > MAX_EXPORT_NAMES * 4 {
        return Err(invalid(name, "unreasonable export table size"));
    }
    let functions_rva = read_u32(bytes, export_offset + 28, name)?;
    let names_rva = read_u32(bytes, export_offset + 32, name)?;
    let ordinals_rva = read_u32(bytes, export_offset + 36, name)?;
    let functions_offset = rva_to_offset(sections, functions_rva)
        .ok_or_else(|| invalid(name, "function table RVA unmapped"))?;
    let names_offset = rva_to_offset(sections, names_rva)
        .ok_or_else(|| invalid(name, "name table RVA unmapped"))?;
    let ordinals_offset = rva_to_offset(sections, ordinals_rva)
        .ok_or_else(|| invalid(name, "ordinal table RVA unmapped"))?;
    if functions_offset + function_count * 4 > bytes.len()
        || names_offset + name_count * 4 > bytes.len()
        || ordinals_offset + name_count * 2 > bytes.len()
    {
        return Err(invalid(name, "export table exceeds file"));
    }

    let export_end = export_rva.checked_add(export_size);
    let mut names = HashSet::new();
    let mut has_forwarder = false;
    for index in 0..name_count {
        let name_rva = read_u32(bytes, names_offset + index * 4, name)?;
        let name_offset = rva_to_offset(sections, name_rva)
            .ok_or_else(|| invalid(name, "export name RVA unmapped"))?;
        let export_name = read_cstr(bytes, name_offset, name)?;
        let ordinal = read_u16(bytes, ordinals_offset + index * 2, name)? as usize;
        if ordinal >= function_count {
            return Err(invalid(name, "export ordinal index out of range"));
        }
        let function_rva = read_u32(bytes, functions_offset + ordinal * 4, name)?;
        if let Some(end) = export_end {
            if function_rva >= export_rva && function_rva < end {
                has_forwarder = true;
            }
        }
        names.insert(export_name);
    }
    Ok(Exports {
        names,
        count: function_count,
        has_forwarder,
    })
}

pub fn validate_component(spec: &ComponentSpec, bytes: &[u8]) -> Result<(), UpdateError> {
    let name = spec.name;
    if bytes.len() < 0x40 || &bytes[..2] != b"MZ" {
        return Err(invalid(name, "missing DOS header"));
    }
    let pe_offset = read_u32(bytes, 0x3c, name)? as usize;
    if bytes.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0".as_slice()) {
        return Err(invalid(name, "missing PE signature"));
    }
    let coff = pe_offset + 4;
    let machine = read_u16(bytes, coff, name)?;
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(invalid(name, "not an x64 image"));
    }
    let section_count = read_u16(bytes, coff + 2, name)? as usize;
    let optional_size = read_u16(bytes, coff + 16, name)? as usize;
    let characteristics = read_u16(bytes, coff + 18, name)?;
    if characteristics & IMAGE_FILE_DLL == 0 {
        return Err(invalid(name, "image is not a DLL"));
    }
    let optional = coff + 20;
    if bytes.len() < optional + optional_size {
        return Err(invalid(name, "truncated optional header"));
    }
    if read_u16(bytes, optional, name)? != PE32_PLUS_MAGIC {
        return Err(invalid(name, "not a PE32+ image"));
    }
    if spec.kind == ComponentKind::Host {
        return Ok(());
    }
    if optional_size < 120 {
        return Err(invalid(name, "optional header lacks data directories"));
    }
    let directory_count = read_u32(bytes, optional + 108, name)?;
    if directory_count < 1 {
        return Err(invalid(name, "optional header has no data directories"));
    }
    let export_rva = read_u32(bytes, optional + 112, name)?;
    let export_size = read_u32(bytes, optional + 116, name)?;
    let sections_offset = optional + optional_size;
    let sections = parse_sections(bytes, sections_offset, section_count, name)?;
    let exports = parse_exports(bytes, &sections, export_rva, export_size, name)?;
    if exports.has_forwarder {
        return Err(invalid(name, "loader exports must not be forwarders"));
    }
    if exports.count < spec.min_exports {
        return Err(invalid(
            name,
            format!(
                "export count {} below minimum {}",
                exports.count, spec.min_exports
            ),
        ));
    }
    for required in spec.required_exports {
        if !exports.names.contains(*required) {
            return Err(invalid(name, format!("missing export {required}")));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::component::ComponentSpec;

    pub(crate) fn write_u16(data: &mut [u8], offset: usize, value: u16) {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn write_u32(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn synthetic_pe(exports: &[(&str, bool)], include_export: bool) -> Vec<u8> {
        const PE_OFFSET: usize = 0x80;
        const RAW_BASE: usize = 0x200;
        const SECTION_RVA: u32 = 0x1000;
        let mut data = vec![0u8; RAW_BASE];
        data[..2].copy_from_slice(b"MZ");
        write_u32(&mut data, 0x3c, PE_OFFSET as u32);
        data[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");
        let coff = PE_OFFSET + 4;
        write_u16(&mut data, coff, IMAGE_FILE_MACHINE_AMD64);
        write_u16(&mut data, coff + 2, u16::from(include_export));
        write_u16(&mut data, coff + 16, 240);
        write_u16(&mut data, coff + 18, IMAGE_FILE_DLL);
        let optional = coff + 20;
        write_u16(&mut data, optional, PE32_PLUS_MAGIC);
        write_u32(&mut data, optional + 108, 16);

        if !include_export {
            return data;
        }
        let count = exports.len();
        let mut blob = vec![0u8; 40];
        let functions_start = blob.len();
        blob.resize(functions_start + count * 4, 0);
        let names_start = blob.len();
        blob.resize(names_start + count * 4, 0);
        let ordinals_start = blob.len();
        blob.resize(ordinals_start + count * 2, 0);
        while blob.len() % 4 != 0 {
            blob.push(0);
        }
        for (index, (name, forwarder)) in exports.iter().enumerate() {
            let name_offset = blob.len();
            blob.extend_from_slice(name.as_bytes());
            blob.push(0);
            let name_rva = SECTION_RVA + name_offset as u32;
            write_u32(&mut blob, names_start + index * 4, name_rva);
            write_u16(&mut blob, ordinals_start + index * 2, index as u16);
            let function_rva = if *forwarder {
                let forwarder_offset = blob.len();
                blob.extend_from_slice(b"DWMAPI.DwmDefWindowProc\0");
                SECTION_RVA + forwarder_offset as u32
            } else {
                0x3000 + index as u32
            };
            write_u32(&mut blob, functions_start + index * 4, function_rva);
        }
        let export_size = blob.len() as u32;
        write_u32(&mut blob, 20, count as u32);
        write_u32(&mut blob, 24, count as u32);
        write_u32(&mut blob, 28, SECTION_RVA + functions_start as u32);
        write_u32(&mut blob, 32, SECTION_RVA + names_start as u32);
        write_u32(&mut blob, 36, SECTION_RVA + ordinals_start as u32);

        let section_header = optional + 240;
        data[section_header..section_header + 6].copy_from_slice(b".rdata");
        write_u32(&mut data, section_header + 8, export_size);
        write_u32(&mut data, section_header + 12, SECTION_RVA);
        write_u32(&mut data, section_header + 16, export_size);
        write_u32(&mut data, section_header + 20, RAW_BASE as u32);
        write_u32(&mut data, optional + 112, SECTION_RVA);
        write_u32(&mut data, optional + 116, export_size);
        data.resize(RAW_BASE + blob.len(), 0);
        data[RAW_BASE..].copy_from_slice(&blob);
        data
    }

    pub(crate) fn loader_pe(spec: &ComponentSpec) -> Vec<u8> {
        let exports: Vec<(&str, bool)> = spec
            .required_exports
            .iter()
            .map(|name| (*name, false))
            .collect();
        let mut bytes = synthetic_pe(&exports, true);
        // 补足 min_exports 需要的 NONAME 序号 (不参与名称检查).
        let extra = spec.min_exports.saturating_sub(exports.len());
        if extra > 0 {
            let mut named: Vec<(&str, bool)> = exports;
            let names: Vec<String> = (0..extra).map(|i| format!("SttExtra{i}")).collect();
            for n in &names {
                named.push((n.as_str(), false));
            }
            bytes = synthetic_pe(&named, true);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{loader_pe, synthetic_pe, write_u16};
    use super::validate_component;
    use crate::component::COMPONENTS;
    use crate::error::UpdateError;

    fn loader_bytes() -> Vec<u8> {
        loader_pe(&COMPONENTS[1])
    }

    #[test]
    fn accepts_valid_host_and_loader() {
        assert!(validate_component(&COMPONENTS[0], &synthetic_pe(&[], false)).is_ok());
        assert!(validate_component(&COMPONENTS[1], &loader_bytes()).is_ok());
    }

    #[test]
    fn rejects_forwarded_loader_export() {
        let spec = COMPONENTS[1];
        let mut exports: Vec<(&str, bool)> = spec
            .required_exports
            .iter()
            .map(|name| (*name, false))
            .collect();
        exports[0].1 = true;
        let bytes = synthetic_pe(&exports, true);
        assert!(matches!(
            validate_component(&spec, &bytes),
            Err(UpdateError::InvalidPe { .. })
        ));
    }

    #[test]
    fn rejects_missing_required_export() {
        let spec = COMPONENTS[1];
        let mut bytes = loader_bytes();
        // 改名第一个导出名 (等长替换), 让必需导出缺失.
        let needle = &b"DllCanUnloadNow"[..];
        let pos = bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        bytes[pos..pos + needle.len()].copy_from_slice(b"DllCanUnload???");
        assert!(matches!(
            validate_component(&spec, &bytes),
            Err(UpdateError::InvalidPe { .. })
        ));
    }

    #[test]
    fn rejects_non_dll_or_truncated() {
        assert!(matches!(
            validate_component(&COMPONENTS[0], b"not a pe"),
            Err(UpdateError::InvalidPe { .. })
        ));
        let mut host = synthetic_pe(&[], false);
        write_u16(&mut host, 0x80 + 4 + 18, 0);
        assert!(validate_component(&COMPONENTS[0], &host).is_err());
    }
}
