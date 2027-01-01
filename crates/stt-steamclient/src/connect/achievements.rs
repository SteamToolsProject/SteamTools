//! 成就编辑只在独立助手中使用当前用户的 Steamworks 接口.
use std::collections::{HashMap, HashSet};
use std::io::Read;

use serde::{Deserialize, Serialize};

mod sdk;

const MAX_ROWS: usize = 8192;
const STALE: &str = "账号、游戏或成就状态已变化，请重新读取后再编辑。";
const OFFLINE: &str = "Steam 离线时只能查看本地缓存，请联网后重新读取再编辑。";
const DISCONNECTED: &str = "保存期间 Steam 连接已断开，请联网后重新读取核对结果。";

#[derive(Serialize, Deserialize)]
pub struct AchievementSnapshot {
    app_id: u32,
    account: u64,
    pub online: bool,
    pub rows: Vec<Row>,
}

#[derive(Serialize, Deserialize)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub description: String,
    pub unlocked: bool,
    pub time: u32,
    pub restricted: bool,
}

// 只通过助手的匿名管道传递账号和修改前的状态.
#[derive(Serialize, Deserialize)]
pub struct AchievementRequest {
    pub app_id: u32,
    edit: Option<Edit>,
}

#[derive(Serialize, Deserialize)]
struct Edit {
    account: u64,
    changes: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
struct Change {
    id: String,
    was_unlocked: bool,
    time: u32,
}

impl AchievementRequest {
    pub fn read(app_id: u32) -> Self {
        Self { app_id, edit: None }
    }
}

impl AchievementSnapshot {
    /// 页面只能选中本次列表中的行, 不能指定账号、游戏或成就标识.
    pub fn edit(&self, indices: &[usize]) -> Result<AchievementRequest, String> {
        if !self.online {
            return Err(OFFLINE.into());
        }
        if indices.is_empty() || indices.len() > self.rows.len() {
            return Err("没有有效的成就修改".into());
        }
        let mut changes = Vec::with_capacity(indices.len());
        let mut seen = HashSet::new();
        for &index in indices {
            let row = self.rows.get(index).ok_or(STALE)?;
            if row.restricted || !seen.insert(&row.id) {
                return Err("包含只读或重复的成就".into());
            }
            changes.push(Change {
                id: row.id.clone(),
                was_unlocked: row.unlocked,
                time: row.time,
            });
        }
        Ok(AchievementRequest {
            app_id: self.app_id,
            edit: Some(Edit {
                account: self.account,
                changes,
            }),
        })
    }
}

trait Client {
    fn snapshot(&self) -> Result<AchievementSnapshot, String>;
    fn set(&self, id: &str, unlocked: bool) -> bool;
    fn store(&self, account: u64) -> Result<(), String>;
}

fn execute(
    client: &impl Client,
    request: AchievementRequest,
) -> Result<AchievementSnapshot, String> {
    let before = client.snapshot()?;
    if before.app_id != request.app_id || before.account == 0 {
        return Err(STALE.into());
    }
    let Some(edit) = request.edit else {
        return Ok(before);
    };
    // 保存使用新助手的连接状态, 不沿用打开编辑器时的结果.
    if !before.online {
        return Err(OFFLINE.into());
    }
    if edit.account != before.account
        || edit.changes.is_empty()
        || edit.changes.len() > before.rows.len()
    {
        return Err(STALE.into());
    }
    // 先校验整批. Steam 可能在进程退出时保存已暂存的修改, 无法保证回滚.
    let mut rows: HashMap<_, _> = before.rows.iter().map(|r| (&r.id, r)).collect();
    for change in &edit.changes {
        let row = rows.remove(&change.id).ok_or(STALE)?;
        if row.restricted || row.unlocked != change.was_unlocked || row.time != change.time {
            return Err(STALE.into());
        }
    }
    for (i, change) in edit.changes.iter().enumerate() {
        if !client.set(&change.id, !change.was_unlocked) {
            return Err(format!(
                "Steam 拒绝了第 {} 项修改。此前已暂存 {i} 项，请重新读取核对。",
                i + 1
            ));
        }
    }
    client.store(edit.account)?;
    let after = client.snapshot()?;
    if !after.online {
        return Err(DISCONNECTED.into());
    }
    let states: HashMap<_, _> = after.rows.iter().map(|r| (&r.id, r.unlocked)).collect();
    if after.app_id != request.app_id
        || after.account != edit.account
        || edit
            .changes
            .iter()
            .any(|c| states.get(&c.id) != Some(&!c.was_unlocked))
    {
        return Err("Steam 回读结果与预期不符，部分修改可能未生效，请重新读取。".into());
    }
    Ok(after)
}

fn handle_request(input: impl Read) -> Result<AchievementSnapshot, String> {
    let request: AchievementRequest =
        serde_json::from_reader(input.take(8 * 1024 * 1024)).map_err(|_| "成就请求无效")?;
    let app_id = request.app_id;
    if app_id == 0 || std::env::var("SteamAppId").ok().as_deref() != Some(&app_id.to_string()) {
        return Err("成就请求与游戏不匹配".into());
    }
    let sdk = sdk::Session::open(app_id)?;
    execute(&sdk, request)
}

pub fn run_achievement_helper() -> i32 {
    let result = handle_request(std::io::stdin().lock());
    i32::from(serde_json::to_writer(std::io::stdout().lock(), &result).is_err())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Mock {
        writes: RefCell<Vec<(String, bool)>>,
        stores: Cell<usize>,
        offline: Cell<bool>,
        disconnect_after_store: bool,
        reject: Option<&'static str>,
        store_err: bool,
        ignore_changes: bool,
    }

    impl Client for Mock {
        fn snapshot(&self) -> Result<AchievementSnapshot, String> {
            let rows = ["FIRST", "SECOND", "THIRD", "PROTECTED"]
                .into_iter()
                .map(|key| {
                    let mut unlocked = key == "SECOND";
                    if !self.ignore_changes {
                        for (id, value) in self.writes.borrow().iter() {
                            if id == key {
                                unlocked = *value;
                            }
                        }
                    }
                    Row {
                        name: key.into(),
                        description: String::new(),
                        id: key.into(),
                        unlocked,
                        time: if unlocked { 88 } else { 0 },
                        restricted: key == "PROTECTED",
                    }
                })
                .collect();
            Ok(AchievementSnapshot {
                app_id: 42,
                account: 7,
                online: !self.offline.get(),
                rows,
            })
        }

        fn set(&self, id: &str, unlocked: bool) -> bool {
            if self.reject == Some(id) {
                return false;
            }
            self.writes.borrow_mut().push((id.into(), unlocked));
            true
        }

        fn store(&self, account: u64) -> Result<(), String> {
            assert_eq!(account, 7);
            self.stores.set(self.stores.get() + 1);
            if self.store_err {
                return Err("未收到回执".into());
            }
            self.offline.set(self.disconnect_after_store);
            Ok(())
        }
    }

    #[test]
    fn offline_cache_is_readable_but_never_stages_changes() {
        let client = Mock::default();
        let request = client.snapshot().unwrap().edit(&[0]).unwrap();
        client.offline.set(true);
        let cached = execute(&client, AchievementRequest::read(42)).unwrap();
        assert!(!cached.online);
        assert!(cached.rows[1].unlocked);
        assert_eq!(cached.rows[1].time, 88);
        assert_eq!(cached.edit(&[0]).err().as_deref(), Some(OFFLINE));
        assert_eq!(execute(&client, request).err().as_deref(), Some(OFFLINE));
        assert!(client.writes.borrow().is_empty());
        assert_eq!(client.stores.get(), 0);

        client.offline.set(false);
        assert!(cached.edit(&[0]).is_err());
        let fresh = execute(&client, AchievementRequest::read(42)).unwrap();
        assert!(fresh.online);
        assert!(fresh.edit(&[0]).is_ok());
    }

    #[test]
    fn edit_only_selected_rows_store_once_and_read_back() {
        let client = Mock::default();
        let before = execute(&client, AchievementRequest::read(42)).unwrap();
        assert!(client.writes.borrow().is_empty());
        assert_eq!(client.stores.get(), 0);
        for invalid in [&[][..], &[0, 0], &[3], &[4]] {
            assert!(before.edit(invalid).is_err());
        }
        let encoded = serde_json::to_vec(&before.edit(&[0, 1]).unwrap()).unwrap();
        let after = execute(&client, serde_json::from_slice(&encoded).unwrap()).unwrap();
        assert_eq!(
            *client.writes.borrow(),
            [("FIRST".into(), true), ("SECOND".into(), false)]
        );
        assert_eq!(client.stores.get(), 1);
        assert!(after.rows[0].unlocked);
        assert!(!after.rows[1].unlocked);
        assert!(!after.rows[2].unlocked);
    }

    #[test]
    fn preflight_rejects_the_whole_batch_before_the_first_write() {
        let client = Mock::default();
        for case in 0..7 {
            let mut request = client.snapshot().unwrap().edit(&[0, 1]).unwrap();
            let edit = request.edit.as_mut().unwrap();
            match case {
                0 => edit.account += 1,
                1 => request.app_id += 1,
                2 => edit.changes[1].time += 1,
                3 => edit.changes[1].was_unlocked = false,
                4 => edit.changes[1].id = "UNKNOWN".into(),
                5 => edit.changes[1].id = "FIRST".into(),
                _ => {
                    edit.changes[1].id = "PROTECTED".into();
                    edit.changes[1].time = 0;
                    edit.changes[1].was_unlocked = false;
                }
            }
            assert_eq!(execute(&client, request).err().as_deref(), Some(STALE));
        }
        assert!(client.writes.borrow().is_empty());
        assert_eq!(client.stores.get(), 0);
    }

    #[test]
    fn refused_row_missing_receipt_and_failed_readback_are_never_success() {
        for (client, message, count) in [
            (
                Mock {
                    reject: Some("SECOND"),
                    ..Mock::default()
                },
                "已暂存 1 项",
                0,
            ),
            (
                Mock {
                    store_err: true,
                    ..Mock::default()
                },
                "未收到回执",
                1,
            ),
            (
                Mock {
                    disconnect_after_store: true,
                    ..Mock::default()
                },
                DISCONNECTED,
                1,
            ),
            (
                Mock {
                    ignore_changes: true,
                    ..Mock::default()
                },
                "回读结果",
                1,
            ),
        ] {
            let request = client.snapshot().unwrap().edit(&[0, 1]).unwrap();
            let error = execute(&client, request).err().unwrap();
            assert!(error.contains(message), "{error}");
            assert_eq!(client.stores.get(), count);
        }
    }
}
