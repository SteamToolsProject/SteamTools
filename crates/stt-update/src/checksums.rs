//! `checksums.sha256` 解析 (sha256sum 格式: `<hex>  <name>`).

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksums {
    by_name: HashMap<String, String>,
}

impl Checksums {
    /// 解析清单文本; 空行和未知格式行跳过.
    pub fn parse(text: &str) -> Self {
        let mut by_name = HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            // sha256sum 输出: `hex  name` 或 `hex *name` (二进制标记).
            let mut parts = line.split_whitespace();
            let (Some(hex), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let name = name.strip_prefix('*').unwrap_or(name);
            by_name.insert(name.to_owned(), hex.to_ascii_lowercase());
        }
        Self { by_name }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.by_name.get(name).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_binary_entries_across_blank_lines() {
        let hex_a = "a".repeat(64);
        let hex_b = "AB".repeat(32);
        let text = format!("{hex_a}  dwmapi.dll\n\n{hex_b} *stbase.dll\n");
        let checksums = Checksums::parse(&text);
        assert_eq!(checksums.len(), 2);
        assert_eq!(checksums.get("dwmapi.dll"), Some(hex_a.as_str()));
        assert_eq!(checksums.get("stbase.dll"), Some("ab".repeat(32).as_str()));
        assert_eq!(checksums.get("missing.dll"), None);
    }

    #[test]
    fn skips_malformed_lines_without_losing_valid_entries() {
        let valid = "a".repeat(64);
        let invalid = "z".repeat(64);
        let text = format!("{valid}\nab  short.dll\n{invalid}  bad.dll\n{valid}  stbase.dll");
        let checksums = Checksums::parse(&text);
        assert_eq!(checksums.len(), 1);
        assert_eq!(checksums.get("stbase.dll"), Some(valid.as_str()));
    }
}
