//! 按 PID 枚举候选模块并做 Denuvo 保护扫描.
//!
//! 只看大模块 (>= 80 MiB) 避免碰系统/运行时小 DLL; 排序对齐 fork:
//! exe 优先, 其余同游戏目录优先, 再按大小降序.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use stt_platform::{process_image_path, process_modules, ProcessModuleInfo};

use crate::protection::{scan_protection_file, DetectionMethod, ProtectionScan};

/// 保护壳模块大小门槛, 避免扫所有小 DLL.
pub const MIN_PACKED_MODULE_BYTES: u32 = 80 * 1024 * 1024;

const STEAM_RUNTIME_MODULES: [&str; 10] = [
    "steamclient.dll",
    "steamclient64.dll",
    "steam_api.dll",
    "steam_api64.dll",
    "tier0_s.dll",
    "tier0_s64.dll",
    "vstdlib_s.dll",
    "vstdlib_s64.dll",
    "gameoverlayrenderer.dll",
    "gameoverlayrenderer64.dll",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleCandidate {
    pub path: PathBuf,
    pub size: u32,
    pub executable: bool,
    pub in_game_tree: bool,
    pub order: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProtectionScanReport {
    pub pid: u32,
    pub denuvo_detected: bool,
    pub method: DetectionMethod,
    pub module_path: Option<PathBuf>,
    pub section_name: String,
    pub module_size: u32,
    pub entry_point_rva: u32,
    pub match_rva: u32,
    pub match_raw_offset: usize,
    pub scanned_modules: usize,
}

impl ProtectionScanReport {
    pub fn summary_line(&self) -> String {
        format!(
            "pid={} denuvo={} method={} scanned={} module={} section={}",
            self.pid,
            self.denuvo_detected,
            self.method.as_str(),
            self.scanned_modules,
            self.module_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy())
                .unwrap_or_else(|| "-".into()),
            if self.section_name.is_empty() {
                "-"
            } else {
                &self.section_name
            }
        )
    }
}

fn file_name_lower(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_steam_runtime_module(name: &str) -> bool {
    STEAM_RUNTIME_MODULES.contains(&name)
}

fn is_system_module_path(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    normalized.contains("\\windows\\system32\\")
        || normalized.contains("\\windows\\syswow64\\")
        || normalized.contains("\\windows\\winsxs\\")
}

fn normalize_dir_prefix(path: &Path) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    let mut text = parent
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    if !text.is_empty() && !text.ends_with('\\') {
        text.push('\\');
    }
    text
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn is_supported_extension(path: &Path) -> (bool, bool) {
    let name = file_name_lower(path);
    (name.ends_with(".exe"), name.ends_with(".dll"))
}

fn order_candidates(lhs: &ModuleCandidate, rhs: &ModuleCandidate) -> Ordering {
    if lhs.executable != rhs.executable {
        return lhs.executable.cmp(&rhs.executable).reverse();
    }
    if !lhs.executable && lhs.in_game_tree != rhs.in_game_tree {
        return lhs.in_game_tree.cmp(&rhs.in_game_tree).reverse();
    }
    if !lhs.executable && lhs.size != rhs.size {
        return rhs.size.cmp(&lhs.size);
    }
    lhs.order.cmp(&rhs.order)
}

/// 过滤并排序候选模块 (纯函数, 单测用).
pub fn select_candidates(
    image_path: Option<&Path>,
    modules: &[ProcessModuleInfo],
) -> Vec<ModuleCandidate> {
    let mut candidates = Vec::new();
    for (index, module) in modules.iter().enumerate() {
        if module.path.as_os_str().is_empty() {
            continue;
        }
        let (executable, dll) = is_supported_extension(&module.path);
        if !executable && !dll {
            continue;
        }
        if module.size < MIN_PACKED_MODULE_BYTES {
            continue;
        }
        let name = file_name_lower(&module.path);
        if !executable && (is_system_module_path(&module.path) || is_steam_runtime_module(&name)) {
            continue;
        }
        candidates.push(ModuleCandidate {
            path: module.path.clone(),
            size: module.size,
            executable,
            in_game_tree: false,
            order: index,
        });
    }

    let game_dir = image_path
        .map(normalize_dir_prefix)
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| candidate.executable)
                .map(|candidate| normalize_dir_prefix(&candidate.path))
        })
        .unwrap_or_default();
    if !game_dir.is_empty() {
        for candidate in &mut candidates {
            if candidate.executable {
                continue;
            }
            let path = normalize_path(&candidate.path);
            candidate.in_game_tree = path.starts_with(&game_dir);
        }
    }

    candidates.sort_by(order_candidates);
    candidates
}

/// 扫描指定进程的候选模块, 命中即返回.
pub fn scan_process_protection(pid: u32) -> ProtectionScanReport {
    let mut report = ProtectionScanReport {
        pid,
        ..Default::default()
    };
    if pid == 0 {
        return report;
    }
    let modules = process_modules(pid);
    let image_path = process_image_path(pid);
    let candidates = select_candidates(image_path.as_deref(), &modules);
    for candidate in candidates {
        report.scanned_modules += 1;
        let Some(scan) = scan_protection_file(&candidate.path) else {
            continue;
        };
        if !scan.denuvo {
            continue;
        }
        fill_report(&mut report, candidate, scan);
        return report;
    }
    report
}

fn fill_report(
    report: &mut ProtectionScanReport,
    candidate: ModuleCandidate,
    scan: ProtectionScan,
) {
    report.denuvo_detected = true;
    report.method = scan.method;
    report.module_path = Some(candidate.path);
    report.section_name = scan.section_name;
    report.module_size = candidate.size;
    report.entry_point_rva = scan.entry_point_rva;
    report.match_rva = scan.match_rva;
    report.match_raw_offset = scan.match_raw_offset;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(path: &str, size: u32) -> ProcessModuleInfo {
        ProcessModuleInfo {
            path: PathBuf::from(path),
            size,
        }
    }

    #[test]
    fn filters_small_and_runtime_modules() {
        let modules = vec![
            module(
                "C:\\Games\\steamapps\\common\\Game\\Game.exe",
                MIN_PACKED_MODULE_BYTES,
            ),
            module(
                "C:\\Games\\steamapps\\common\\Game\\small.dll",
                MIN_PACKED_MODULE_BYTES - 1,
            ),
            module(
                "C:\\Games\\steamapps\\common\\Game\\steam_api64.dll",
                MIN_PACKED_MODULE_BYTES,
            ),
            module("C:\\Windows\\System32\\big.dll", MIN_PACKED_MODULE_BYTES),
            module(
                "C:\\Games\\steamapps\\common\\Game\\huge.dll",
                MIN_PACKED_MODULE_BYTES + 1,
            ),
            module(
                "C:\\Games\\steamapps\\common\\Game\\readme.txt",
                MIN_PACKED_MODULE_BYTES,
            ),
        ];
        let candidates = select_candidates(
            Some(Path::new("C:\\Games\\steamapps\\common\\Game\\Game.exe")),
            &modules,
        );
        let names: Vec<_> = candidates
            .iter()
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Game.exe", "huge.dll"]);
        assert!(candidates[0].executable);
        assert!(candidates[1].in_game_tree);
    }

    #[test]
    fn game_tree_modules_rank_before_other_dlls_by_size() {
        let modules = vec![
            module("C:\\Other\\tool.dll", MIN_PACKED_MODULE_BYTES + 500),
            module(
                "C:\\Games\\steamapps\\common\\Game\\small.dll",
                MIN_PACKED_MODULE_BYTES + 1,
            ),
            module(
                "C:\\Games\\steamapps\\common\\Game\\large.dll",
                MIN_PACKED_MODULE_BYTES + 2,
            ),
            module(
                "C:\\Games\\steamapps\\common\\Game\\Game.exe",
                MIN_PACKED_MODULE_BYTES,
            ),
        ];
        let candidates = select_candidates(
            Some(Path::new("C:\\Games\\steamapps\\common\\Game\\Game.exe")),
            &modules,
        );
        let names: Vec<_> = candidates
            .iter()
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Game.exe", "large.dll", "small.dll", "tool.dll"]);
        assert!(!candidates[3].in_game_tree);
        assert!(candidates[1].in_game_tree);
    }

    #[test]
    fn system_exe_is_kept_but_system_dll_is_dropped() {
        let modules = vec![
            module("C:\\Windows\\System32\\game.exe", MIN_PACKED_MODULE_BYTES),
            module("C:\\Windows\\System32\\game.dll", MIN_PACKED_MODULE_BYTES),
        ];
        let candidates = select_candidates(None, &modules);
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].path.file_name().unwrap().to_string_lossy(),
            "game.exe"
        );
    }
}
