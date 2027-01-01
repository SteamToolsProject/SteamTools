//! 按需启动非提权的短期助手, 不占用联机会话或阻塞客户端界面.
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use stt_steamclient::{AchievementRequest, AchievementSnapshot, CONNECT_HELPER_FILE_NAME};
use stt_steamui::{achievement_text as text, AchievementSession};

struct Loaded {
    name: String,
    snapshot: AchievementSnapshot,
    saved: usize,
}

pub(super) struct Session {
    root: PathBuf,
    app_id: u32,
    loaded: Option<Loaded>,
    job: Option<JoinHandle<Result<Option<Loaded>, String>>>,
    alive: Arc<()>,
}

impl Session {
    pub fn new(root: &Path, app_id: u32) -> Self {
        Self {
            root: root.into(),
            app_id,
            loaded: None,
            job: None,
            alive: Arc::new(()),
        }
    }
}

fn confirmation(app_id: u32, current: &Loaded, indices: &[usize]) -> String {
    let mut names = String::new();
    let mut unlock = 0;
    for (i, &index) in indices.iter().enumerate() {
        let row = &current.snapshot.rows[index];
        unlock += usize::from(!row.unlocked);
        if i < 5 {
            let action = text(if row.unlocked { "remove" } else { "add" });
            let name = if row.name.is_empty() {
                &row.id
            } else {
                &row.name
            };
            names.push_str(&format!("\n{action}  {}", short_label(name)));
        }
    }
    if indices.len() > 5 {
        names.push('\n');
        names.push_str(&text("more").replace("{n}", &(indices.len() - 5).to_string()));
    }
    format!(
        "{}\n{}  (AppID {app_id})\n\n{} {unlock}  ·  {} {}\n{names}\n\n{}\n{}",
        text("question"),
        short_label(&current.name),
        text("add"),
        text("remove"),
        indices.len() - unlock,
        text("loss"),
        text("warning")
    )
}

fn short_label(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(55).collect()
}

impl AchievementSession for Session {
    fn start(&mut self, changed: Option<&[usize]>) -> Result<(), String> {
        if self.job.is_some() {
            return Err("正在处理上一项请求".into());
        }
        let app_id = self.app_id;
        let (request, prompt, saved) = if let Some(indices) = changed {
            let current = self.loaded.as_ref().ok_or("请先重新读取成就")?;
            let request = current.snapshot.edit(indices)?;
            (
                request,
                Some(confirmation(app_id, current, indices)),
                indices.len(),
            )
        } else {
            (AchievementRequest::read(app_id), None, 0)
        };
        let root = self.root.clone();
        let name = self.loaded.as_ref().map(|current| current.name.clone());
        let alive = Arc::downgrade(&self.alive);
        let job = thread::Builder::new()
            .name("stt-achievements".into())
            .spawn(move || {
                if let Some(prompt) = prompt {
                    if !stt_platform::confirm_achievement_changes(text("confirm"), &prompt) {
                        return Ok(None);
                    }
                }
                if alive.upgrade().is_none() {
                    return Ok(None);
                }
                let snapshot = run_helper(&root, &request)?;
                let name = name.unwrap_or_else(|| {
                    stt_config::managed_app_names(&root, &[app_id])
                        .display
                        .remove(&app_id)
                        .unwrap_or_default()
                });
                Ok(Some(Loaded {
                    name,
                    snapshot,
                    saved,
                }))
            })
            .map_err(|_| "无法启动成就任务")?;
        self.job = Some(job);
        Ok(())
    }

    fn poll(&mut self) -> Option<Result<Value, String>> {
        if !self.job.as_ref()?.is_finished() {
            return None;
        }
        let result = self
            .job
            .take()?
            .join()
            .unwrap_or_else(|_| Err("成就任务异常退出".into()));
        Some(match result {
            Ok(None) => Ok(json!({"cancelled":true})),
            Ok(Some(loaded)) => {
                let reply = json!({
                    "name": loaded.name,
                    "online": loaded.snapshot.online,
                    "rows": loaded.snapshot.rows,
                    "saved": loaded.saved,
                });
                self.loaded = Some(loaded);
                Ok(reply)
            }
            Err(error) => {
                self.loaded = None;
                Err(error)
            }
        })
    }
}

fn run_helper(root: &Path, request: &AchievementRequest) -> Result<AchievementSnapshot, String> {
    let dir = stt_platform::data_dir(root).join("connect");
    let helper = dir.join(CONNECT_HELPER_FILE_NAME);
    let _files = crate::connect_bundle::prepare(&helper)
        .map_err(|_| "成就组件准备失败，请检查安装文件。")?;
    let payload = serde_json::to_vec(request).map_err(|_| "无法编码成就请求")?;
    let mut child = Command::new(helper)
        .arg("--achievements")
        .current_dir(dir)
        .env("SteamAppId", request.app_id.to_string())
        .env("SteamGameId", request.app_id.to_string())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动成就助手")?;

    let mut input = child.stdin.take().ok_or("助手输入管道不可用")?;
    let output = child.stdout.take().ok_or("助手输出管道不可用")?;
    // 同时排空管道和等待退出. 大列表不能先等进程结束再读.
    thread::scope(|scope| {
        let io = thread::Builder::new()
            .name("stt-achievement-io".into())
            .spawn_scoped(scope, move || {
                input.write_all(&payload).map_err(|_| "发送成就请求失败")?;
                drop(input);
                let mut bytes = Vec::new();
                output
                    .take(32 * 1024 * 1024)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "读取成就结果失败")?;
                serde_json::from_slice::<Result<AchievementSnapshot, String>>(&bytes)
                    .map_err(|_| "成就助手返回了无效数据")?
            });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(None) if io.is_ok() && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(40));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("成就助手超时或异常退出，请重新读取核对。".into());
                }
            }
        }
        io.map_err(|_| "无法建立成就通信")?
            .join()
            .map_err(|_| "成就通信中断")?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_display_fields_reach_the_editor_and_cancel_preserves_the_snapshot() {
        let mut session = Session::new(Path::new("."), 42);
        assert!(session.start(Some(&[0])).is_err());
        let snapshot = serde_json::from_value(json!({
            "app_id":42, "account":7, "online":true, "rows":[
                {"id":"NEW","name":"出发\n","description":"","unlocked":false,"time":0,"restricted":false},
                {"id":"OLD","name":"","description":"","unlocked":true,"time":12,"restricted":false}
            ]
        })).unwrap();
        let loaded = Loaded {
            name: "测试游戏".into(),
            snapshot,
            saved: 0,
        };
        let message = confirmation(42, &loaded, &[0, 1]);
        assert!(message.contains("AppID 42"));
        assert!(message.contains(&format!("{} 1  ·  {} 1", text("add"), text("remove"))));
        assert!(message.contains(&format!("{}  OLD", text("remove"))));
        assert!(message.contains(text("loss")));
        session.job = Some(thread::spawn(move || Ok(Some(loaded))));
        let wait = |session: &mut Session| loop {
            if let Some(reply) = session.poll() {
                break reply.unwrap();
            }
            thread::yield_now();
        };
        let response = wait(&mut session);
        assert_eq!(response["rows"][0]["id"], "NEW");
        assert_eq!(response["online"], true);
        assert!(!response.to_string().contains("account"));
        assert!(session.start(Some(&[2])).is_err());
        session.job = Some(thread::spawn(|| Ok(None)));
        assert_eq!(wait(&mut session), json!({"cancelled":true}));
        let mut cached = session.loaded.take().unwrap();
        cached.snapshot.online = false;
        session.job = Some(thread::spawn(|| Ok(Some(cached))));
        let reply = wait(&mut session);
        assert_eq!(reply["online"], false);
        assert_eq!(reply["rows"], response["rows"]);
        assert!(!reply.to_string().contains("account"));
        assert!(session.start(Some(&[0])).is_err());
        assert!(session.job.is_none());
    }
}
