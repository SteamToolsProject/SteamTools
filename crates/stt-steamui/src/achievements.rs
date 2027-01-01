//! 编辑器只在发起右键的库窗口轮询, 不把账号数据放进全局设置快照.
use serde_json::{json, Value};
use std::sync::OnceLock;

use crate::config_panel::EvalTarget;

const SCRIPT: &str = include_str!("../ui/src/achievements.js");
const STRINGS: &str = include_str!("../ui/src/achievements.i18n.json");

fn translation_key(locale: &str) -> &str {
    let mut parts = locale.split('-');
    let language = parts.next().unwrap_or_default();
    if language != "zh" {
        return language;
    }
    match parts.next() {
        Some("hant" | "tw" | "hk" | "mo") => "zh-TW",
        _ => "zh-CN",
    }
}

fn labels() -> &'static Value {
    static LABELS: OnceLock<Value> = OnceLock::new();
    LABELS.get_or_init(|| {
        let mut table: Value = serde_json::from_str(STRINGS).expect("achievement translations");
        let locale = stt_platform::user_interface_language().unwrap_or_default();
        let tag = locale.to_ascii_lowercase();
        let key = translation_key(&tag);
        let mut labels = if table.get(key).is_some() {
            table[key].take()
        } else {
            table["en"].take()
        };
        labels["locale"] = Value::String(locale);
        labels
    })
}

/// 菜单、编辑器和系统确认共用同一份文案.
pub fn achievement_text(key: &str) -> &'static str {
    labels()[key].as_str().unwrap_or_default()
}

pub trait AchievementSession: Send {
    /// None 重新读取, Some 仅提交当前列表中的指定行.
    fn start(&mut self, changed: Option<&[usize]>) -> Result<(), String>;
    fn poll(&mut self) -> Option<Result<Value, String>>;
}

pub(super) struct Editor {
    pub key: String,
    app_id: u32,
    session: Box<dyn AchievementSession>,
    mounted: bool,
    busy: bool,
    reply: Option<Value>,
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("app_id", &self.app_id)
            .field("busy", &self.busy)
            .finish()
    }
}

impl Editor {
    pub fn new(key: String, app_id: u32, session: Box<dyn AchievementSession>) -> Self {
        Self {
            key,
            app_id,
            session,
            mounted: false,
            busy: false,
            reply: None,
        }
    }

    fn start(&mut self, indices: Option<&[usize]>) {
        match self.session.start(indices) {
            Ok(()) => self.busy = true,
            Err(error) => self.reply = Some(json!({"error": error})),
        }
    }

    pub fn step(&mut self, target: &mut dyn EvalTarget) -> Result<bool, String> {
        if !self.mounted {
            let script = format!("({SCRIPT})({}, {})", self.app_id, labels());
            if target.eval("achievement_open", &script)? != true {
                return Ok(false);
            }
            self.mounted = true;
            self.start(None);
        }
        if self.busy {
            if let Some(result) = self.session.poll() {
                self.busy = false;
                self.reply = Some(result.unwrap_or_else(|error| json!({"error": error})));
            }
        }
        // 求值失败保留回执, 下轮只重发结果, 绝不重放保存请求.
        let reply = self.reply.as_ref().unwrap_or(&Value::Null);
        let command = target.eval(
            "achievement_poll",
            &format!("window.__sttAchievements?.poll({reply}) ?? null"),
        )?;
        self.reply = None;
        if command.is_null() {
            return Ok(false);
        }
        if !self.busy {
            if command == "reload" {
                self.start(None);
            } else if let Some(values) = command.get("changed").and_then(Value::as_array) {
                let indices = values
                    .iter()
                    .map(|v| usize::try_from(v.as_u64()?).ok())
                    .collect::<Option<Vec<_>>>();
                if let Some(indices) = indices {
                    self.start(Some(&indices));
                } else {
                    self.reply = Some(json!({"error":achievement_text("retry")}));
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn translations_cover_dialog_and_confirmation() {
        assert_eq!(translation_key("zh-hant-hk"), "zh-TW");
        assert_eq!(translation_key("zh-sg"), "zh-CN");
        assert_eq!(translation_key("ja-jp"), "ja");
        let table: Value = serde_json::from_str(STRINGS).unwrap();
        for labels in table.as_object().unwrap().values() {
            for (key, value) in table["en"].as_object().unwrap() {
                let text = labels[key].as_str().unwrap();
                assert!(!text.trim().is_empty());
                assert_eq!(
                    text.contains("{n}"),
                    value.as_str().unwrap().contains("{n}")
                );
            }
        }
    }

    struct TestPage {
        next: Value,
        fail: bool,
    }

    impl EvalTarget for TestPage {
        fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String> {
            if phase == "achievement_open" {
                assert!(js.contains(")(42, {"));
                assert!(js.contains(achievement_text("title")));
                return Ok(json!(true));
            }
            assert_eq!(phase, "achievement_poll");
            if self.fail {
                return Err("lost".into());
            }
            if js.contains("\"saved\":1") {
                self.next = json!("idle");
            }
            Ok(self.next.clone())
        }
    }

    #[derive(Default)]
    struct TestSession {
        writes: Arc<Mutex<Vec<Vec<usize>>>>,
        delay: usize,
    }

    impl AchievementSession for TestSession {
        fn start(&mut self, changed: Option<&[usize]>) -> Result<(), String> {
            if let Some(indices) = changed {
                self.writes.lock().unwrap().push(indices.to_owned());
                self.delay = 1;
            }
            Ok(())
        }
        fn poll(&mut self) -> Option<Result<Value, String>> {
            if self.delay != 0 {
                self.delay -= 1;
                return None;
            }
            Some(Ok(json!({"saved": self.writes.lock().unwrap().len()})))
        }
    }

    #[test]
    fn duplicate_polls_and_a_lost_reply_do_not_repeat_a_write() {
        let session = TestSession::default();
        let writes = session.writes.clone();
        let mut editor = Editor::new("library".into(), 42, Box::new(session));
        let mut target = TestPage {
            next: json!("idle"),
            fail: false,
        };
        editor.step(&mut target).unwrap();
        target.next = json!({"changed":[1,3]});
        editor.step(&mut target).unwrap();
        editor.step(&mut target).unwrap();
        target.fail = true;
        assert!(editor.step(&mut target).is_err());
        target.fail = false;
        editor.step(&mut target).unwrap();
        assert_eq!(target.next, "idle");
        assert_eq!(*writes.lock().unwrap(), [vec![1, 3]]);
        target.next = Value::Null;
        assert!(!editor.step(&mut target).unwrap());
    }
}
