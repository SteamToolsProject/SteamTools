//! 仅成就编辑器需要译文, 常驻的统计缓存不保存各语言文本.

use super::{
    read_kv_file, restricted, schema_path, visit_achievements, AppId, HashMap, KvNode, Path,
};

#[derive(Default)]
pub(crate) struct Display {
    pub restricted: bool,
    pub name: Label,
    pub description: Label,
}

#[derive(Default)]
pub(crate) struct Label {
    preferred: Option<String>,
    fallback: Option<String>,
}

impl Label {
    fn read(node: Option<&KvNode>, languages: &[&str]) -> Self {
        let Some(node) = node else {
            return Self::default();
        };
        let lookup = |key: &str| {
            node.find(key)
                .and_then(KvNode::string_value)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let preferred = languages.iter().find_map(|key| lookup(key));
        let fallback = if preferred.is_none() {
            node.string_value()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .or_else(|| lookup("default"))
                .or_else(|| lookup("english"))
        } else {
            None
        };
        let bounded = |s: &str| s.chars().take(512).collect();
        Self {
            preferred: preferred.map(bounded),
            fallback: fallback.map(bounded),
        }
    }

    pub fn resolve(&self, sdk: impl FnOnce() -> String) -> String {
        if let Some(text) = &self.preferred {
            return text.clone();
        }
        let text = sdk();
        if text.trim().is_empty() {
            return self.fallback.clone().unwrap_or_default();
        }
        text
    }
}

pub(crate) fn load(root: &Path, app_id: AppId, locale: &str) -> HashMap<String, Display> {
    let mut entries = HashMap::<String, Display>::new();
    let Some(nodes) = read_kv_file(&schema_path(root, app_id)) else {
        return entries;
    };
    let languages = stt_config::steam_languages(locale);
    visit_achievements(&nodes, app_id, |stat, bit, id| {
        if id.is_empty() {
            return;
        }
        let entry = entries.entry(id.to_owned()).or_default();
        entry.restricted |= restricted(stat) || restricted(bit);
        if let Some(display) = bit.find("display") {
            entry.name = Label::read(display.find("name"), languages);
            entry.description = Label::read(display.find("desc"), languages);
        }
    });
    entries
}
