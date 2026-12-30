//! 走 DevTools 管道的 CDP 通道, 不开端口.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use stt_platform::DevToolsPipe;

use crate::cdp_bridge::{
    hosts_nav_entry, is_mount_news, is_popup_menu_target, is_store_app_url, log_panel_step,
    parse_pending_jobs, wants_panel_tick, StoreCdpPoll, StorePendingJob, DRAIN_JS,
};
use crate::config_panel::{
    apply_library_menu_drain, library_menu_inject_js, panel_step, EvalTarget, PanelBridge,
    PanelState, ViewRole, LIBRARY_MENU_DRAIN_JS,
};

/// 单次调用上限, 比 ws 版宽松些.
const CALL_TIMEOUT: Duration = Duration::from_millis(2500);
const REPLY_QUEUE_CAPACITY: usize = 64;
const MAX_PARKED_REPLIES: usize = 256;

#[derive(Default)]
struct PipeFrameCounters {
    dropped_events: AtomicU64,
    dropped_replies: AtomicU64,
    parked_overflows: AtomicU64,
}

/// 一个 CDP 目标 (页面 / iframe).
#[derive(Debug, Clone)]
pub struct PipeTarget {
    pub target_id: String,
    pub kind: String,
    pub url: String,
    pub title: String,
}

/// 挂在 DevTools 管道上的 browser 级 CDP 会话.
pub struct CdpPipeSession {
    pipe: Arc<DevToolsPipe>,
    rx: mpsc::Receiver<Value>,
    next_id: u64,
    counters: Arc<PipeFrameCounters>,
    /// 已收到但当前调用不认领的 reply.
    parked: VecDeque<Value>,
}

impl CdpPipeSession {
    /// 接管管道并起读线程, 读是阻塞的不能占轮询线程.
    pub fn new(pipe: DevToolsPipe) -> Self {
        let pipe = Arc::new(pipe);
        let (tx, rx) = mpsc::sync_channel(REPLY_QUEUE_CAPACITY);
        let reader = Arc::clone(&pipe);
        let counters = Arc::new(PipeFrameCounters::default());
        let reader_counters = Arc::clone(&counters);
        // 起线程失败就走超时回退, 不用在这里处理.
        let _ = std::thread::Builder::new()
            .name("cdp-pipe".into())
            .spawn(move || read_loop(&reader, &tx, &reader_counters));
        Self {
            pipe,
            rx,
            next_id: 0,
            counters,
            parked: VecDeque::new(),
        }
    }

    /// 发一条命令并等它的回复. `session` 为 `None` 时走 browser 级.
    pub fn call(
        &mut self,
        method: &str,
        params: Option<Value>,
        session: Option<&str>,
    ) -> Result<Value, String> {
        if self.counters.dropped_replies.load(Ordering::Relaxed) != 0 {
            return Err(format!("pipe reply_loss: {method}"));
        }
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({"id": id, "method": method});
        if let Some(p) = params {
            msg["params"] = p;
        }
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.pipe
            .send(&msg.to_string())
            .map_err(|e| format!("pipe send: {e}"))?;

        // 先翻一遍暂存区: 上一次调用可能已经把这条回复收下来了.
        if let Some(v) = self.take_parked(id) {
            return unwrap_reply(&v);
        }
        let deadline = std::time::Instant::now() + CALL_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(format!("pipe timeout: {method}"));
            }
            let v = self
                .rx
                .recv_timeout(left)
                .map_err(|_| format!("pipe timeout: {method}"))?;
            if self.counters.dropped_replies.load(Ordering::Relaxed) != 0 {
                return Err(format!("pipe reply_loss: {method}"));
            }
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return unwrap_reply(&v);
            }
            if self.parked.len() == MAX_PARKED_REPLIES {
                self.counters
                    .parked_overflows
                    .fetch_add(1, Ordering::Relaxed);
                return Err(format!("pipe parked_overflow: {method}"));
            }
            self.parked.push_back(v);
        }
    }

    fn take_parked(&mut self, id: u64) -> Option<Value> {
        let pos = self
            .parked
            .iter()
            .position(|v| v.get("id").and_then(Value::as_u64) == Some(id))?;
        self.parked.remove(pos)
    }

    /// 列出当前所有目标 (等价于 ws 版的 `GET /json`).
    pub fn targets(&mut self) -> Result<Vec<PipeTarget>, String> {
        let r = self.call("Target.getTargets", None, None)?;
        let arr = r
            .get("targetInfos")
            .and_then(Value::as_array)
            .ok_or("no targetInfos")?;
        Ok(arr
            .iter()
            .map(|t| PipeTarget {
                target_id: str_field(t, "targetId"),
                kind: str_field(t, "type"),
                url: str_field(t, "url"),
                title: str_field(t, "title"),
            })
            .collect())
    }

    /// 附着到目标拿 `sessionId`, 必须带 `flatten: true`.
    pub fn attach(&mut self, target_id: &str) -> Result<String, String> {
        let r = self.call(
            "Target.attachToTarget",
            Some(json!({"targetId": target_id, "flatten": true})),
            None,
        )?;
        r.get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "no sessionId".into())
    }

    pub fn detach(&mut self, session: &str) {
        let _ = self.call(
            "Target.detachFromTarget",
            Some(json!({"sessionId": session})),
            None,
        );
    }

    /// 求值取回. `awaitPromise` 要 false, `userGesture` 要 true.
    pub fn eval_value(&mut self, session: &str, expression: &str) -> Result<Value, String> {
        let result = self.call(
            "Runtime.evaluate",
            Some(json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false,
                "userGesture": true,
            })),
            Some(session),
        )?;
        let r = result.get("result").cloned().unwrap_or(Value::Null);
        if r.get("subtype").and_then(Value::as_str) == Some("error") {
            return Err(format!("js error: {r}"));
        }
        Ok(r.get("value").cloned().unwrap_or(Value::Null))
    }
}

/// 是不是商店 app 页.
const PROBE_JS: &str = r#"(function(){var h=String(location.href||"");var p=String(location.pathname||"");return /store\.steampowered\.com/.test(h)&&/^\/app\/\d+(?:\/|$)/.test(p);})()"#;

/// 一次轮询: 找商店页并取回 pending.
pub fn poll_store_pipe(session: &mut CdpPipeSession, inject_js: &str) -> StoreCdpPoll {
    poll_store_with_targets(session, inject_js).0
}

// 同一轮里商店和面板共用页面列表. 右键弹出的新菜单仍然单独刷新.
fn poll_store_with_targets(
    session: &mut CdpPipeSession,
    inject_js: &str,
) -> (StoreCdpPoll, Vec<PipeTarget>) {
    let mut out = StoreCdpPoll::default();
    let targets = match session.targets() {
        Ok(t) => t,
        Err(e) => {
            out.notes.push(format!("cdp_list_err={e}"));
            return (out, Vec::new());
        }
    };
    // 能应答 Target.getTargets 就说明通道是活的.
    out.cdp_up = true;

    let mut samples: Vec<String> = Vec::new();
    for t in &targets {
        if t.kind != "page" && t.kind != "iframe" {
            continue;
        }
        // 与 ws 版一致: 跳过明显无用的菜单空白页.
        if t.url.starts_with("about:blank")
            && (t.title.contains("Menu") || t.title.contains("Supernav"))
        {
            continue;
        }
        if samples.len() < 8 {
            samples.push(format!(
                "{}||{}",
                t.title.chars().take(24).collect::<String>(),
                t.url.chars().take(80).collect::<String>()
            ));
        }
        // 有 url 就不用对每个 page 盲试.
        if !is_store_app_url(&t.url) {
            continue;
        }
        match inject_one(session, &t.target_id, inject_js) {
            // 不是 app 页是常态, 不记 note.
            Ok(Injected::NotAnAppPage) => {}
            Ok(Injected::Done {
                mounted,
                removed,
                pending,
            }) => {
                out.store_pages += 1;
                // 摘按钮不算注入, 否则关掉工具反而在日志里像挂上了.
                if removed {
                    out.notes.push(format!("cdp_teardown ok url={}", t.url));
                } else if mounted {
                    out.injected += 1;
                    out.notes.push(format!("cdp_injected ok url={}", t.url));
                }
                // 管道模式 store_targets 存 target id, 回写按钮时 attach 用.
                if !out.store_targets.contains(&t.target_id) {
                    out.store_targets.push(t.target_id.clone());
                }
                for job in pending {
                    out.pending_app_ids.push(job.app_id);
                    out.pending_jobs.push(job);
                }
            }
            Err(e) => out.notes.push(format!("cdp_page_err={e} url={}", t.url)),
        }
    }

    if out.store_pages == 0 && out.injected == 0 && out.notes.is_empty() {
        out.notes.push(format!(
            "cdp_store_pages=0 total={} samples={}",
            targets.len(),
            samples.join(" | ")
        ));
    }
    (out, targets)
}

/// 区分不是 app 页和出错, 前者是常态.
enum Injected {
    NotAnAppPage,
    Done {
        mounted: bool,
        removed: bool,
        pending: Vec<StorePendingJob>,
    },
}

/// 附着注入后必 detach, 不然会攒僵尸会话.
fn inject_one(
    session: &mut CdpPipeSession,
    target_id: &str,
    inject_js: &str,
) -> Result<Injected, String> {
    let sid = session.attach(target_id)?;
    let r = inject_in_session(session, &sid, inject_js);
    session.detach(&sid);
    r
}

fn inject_in_session(
    session: &mut CdpPipeSession,
    sid: &str,
    inject_js: &str,
) -> Result<Injected, String> {
    match session.eval_value(sid, PROBE_JS) {
        Ok(v) if v.as_bool() == Some(true) => {}
        Ok(_) => return Ok(Injected::NotAnAppPage),
        Err(e) => return Err(format!("probe: {e}")),
    }
    let res = session
        .eval_value(sid, inject_js)
        .map_err(|e| format!("eval inject: {e}"))?;
    let mounted = is_mount_news(&res);
    let removed = res.as_str() == Some("removed");
    let pending = match session.eval_value(sid, DRAIN_JS) {
        Ok(p) => parse_pending_jobs(&p),
        Err(_) => Vec::new(),
    };
    Ok(Injected::Done {
        mounted,
        removed,
        pending,
    })
}

/// 管道模式: 对已知 target 回写入库结果到按钮.
fn push_store_feedback_pipe(
    session: &mut CdpPipeSession,
    targets: &[String],
    js: &str,
    on_log: &mut dyn FnMut(String),
) {
    if js.is_empty() || targets.is_empty() {
        return;
    }
    for tid in targets {
        let Ok(sid) = session.attach(tid) else {
            continue;
        };
        if let Err(e) = session.eval_value(&sid, js) {
            on_log(format!("catalog_add=feedback_err {e}"));
        }
        session.detach(&sid);
    }
}

/// 管道会话上的一个页面; 有了它面板逻辑就能跟端口版共用一份.
struct PipeEval<'a> {
    session: &'a mut CdpPipeSession,
    sid: &'a str,
    target_id: &'a str,
    url: &'a str,
    on_log: &'a mut dyn FnMut(String),
}

impl EvalTarget for PipeEval<'_> {
    fn eval(&mut self, phase: &str, js: &str) -> Result<Value, String> {
        let started = Instant::now();
        let result = self.session.eval_value(self.sid, js);
        let id = self.session.next_id;
        if let Err(error) = &result {
            (self.on_log)(format!(
                "config_ui=eval transport=pipe target={} url={} phase={phase} id={id} elapsed_ms={} class={} error={error}",
                self.target_id,
                sanitize_url(self.url),
                started.elapsed().as_millis(),
                pipe_error_class(error),
            ));
        }
        result
    }
}

/// 配置页一轮 (管道通道).
fn poll_panel_pipe(
    session: &mut CdpPipeSession,
    targets: &mut [PipeTarget],
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    enabled: bool,
    on_log: &mut dyn FnMut(String),
) {
    state.begin_round();
    state.owner_last(targets, |t| &t.target_id);
    for t in targets.iter() {
        if t.kind != "page" && t.kind != "iframe" {
            continue;
        }
        if !wants_panel_tick(&t.url, &t.title) {
            continue;
        }
        let Ok(sid) = session.attach(&t.target_id) else {
            continue;
        };
        let role = ViewRole {
            enabled,
            hosts_entry: hosts_nav_entry(&t.url, &t.title),
        };
        let stepped = {
            let mut page = PipeEval {
                session,
                sid: &sid,
                target_id: &t.target_id,
                url: &t.url,
                on_log,
            };
            panel_step(&t.target_id, &mut page, bridge, state, role)
        };
        session.detach(&sid);
        match stepped {
            Ok(out) => log_panel_step(&out, &t.title, on_log),
            Err(e) => on_log(format!("config_ui=page_err {e}")),
        }
    }
    // 右键后 Steam 才创建独立 popup; 重新取一次 target, 不必等下一轮.
    let refreshed = if state.pending_menu().is_some() {
        session.targets().ok().filter(|targets| !targets.is_empty())
    } else {
        None
    };
    let menu_targets = refreshed.as_deref().unwrap_or(targets);
    poll_library_menu_pipe(session, menu_targets, bridge, state, on_log);
}

fn poll_library_menu_pipe(
    session: &mut CdpPipeSession,
    targets: &[PipeTarget],
    bridge: &mut dyn PanelBridge,
    state: &mut PanelState,
    on_log: &mut dyn FnMut(String),
) {
    if let Some((key, app_id)) = state
        .active_menu()
        .map(|(key, app_id)| (key.to_owned(), app_id))
    {
        let Some(target) = targets.iter().find(|target| target.target_id == key) else {
            state.clear_active_menu();
            return;
        };
        match session.attach(&target.target_id) {
            Ok(sid) => {
                match session.eval_value(&sid, LIBRARY_MENU_DRAIN_JS) {
                    Ok(value) => {
                        let has_actions = value
                            .get("q")
                            .and_then(Value::as_array)
                            .is_some_and(|actions| !actions.is_empty());
                        let (alive, dropped) =
                            apply_library_menu_drain(&value, app_id, bridge, state);
                        if dropped > 0 {
                            on_log(format!("config_ui=library_menu dropped_actions={dropped}"));
                        }
                        if has_actions {
                            if let Err(e) = dispatch_escape(session, &sid) {
                                on_log(format!("config_ui=library_menu escape_err {e}"));
                            }
                        }
                        if !alive {
                            state.clear_active_menu();
                        }
                    }
                    Err(_) => state.clear_active_menu(),
                }
                session.detach(&sid);
            }
            Err(_) => state.clear_active_menu(),
        }
    }

    let Some((source_key, app_id, point)) = state
        .pending_menu()
        .map(|(key, app_id, point)| (key.to_owned(), app_id, point))
    else {
        return;
    };
    let dlc_only = bridge.dlc_only_apps().contains(&app_id);
    let managed = !dlc_only && bridge.managed_apps().contains(&app_id);
    let missing_dlc = if managed || dlc_only {
        bridge.missing_dlc(app_id)
    } else {
        None
    };
    if let Some(target) = targets.iter().find(|target| target.target_id == source_key) {
        let result = session.attach(&target.target_id).and_then(|sid| {
            let value = session.eval_value(
                &sid,
                &library_menu_inject_js(app_id, managed, dlc_only, missing_dlc, point),
            );
            session.detach(&sid);
            value
        });
        if let Ok(value) = result {
            let status = value.get("s").and_then(Value::as_str).unwrap_or("invalid");
            if matches!(status, "injected" | "already") {
                state.activate_menu(&target.target_id, app_id);
                on_log(format!(
                    "config_ui=library_menu {status} app_id={app_id} target=source"
                ));
                return;
            }
        }
    }
    for target in targets
        .iter()
        .filter(|target| is_popup_menu_target(&target.url, &target.title))
    {
        let result = session.attach(&target.target_id).and_then(|sid| {
            let value = session.eval_value(
                &sid,
                &library_menu_inject_js(app_id, managed, dlc_only, missing_dlc, None),
            );
            session.detach(&sid);
            value
        });
        let Ok(value) = result else {
            continue;
        };
        let status = value.get("s").and_then(Value::as_str).unwrap_or("invalid");
        if matches!(status, "injected" | "already") {
            state.activate_menu(&target.target_id, app_id);
            on_log(format!(
                "config_ui=library_menu {status} app_id={app_id} title={}",
                target.title.chars().take(32).collect::<String>()
            ));
            return;
        }
        if status != "hidden" {
            on_log(format!(
                "config_ui=library_menu waiting state={status} title={}",
                target.title.chars().take(32).collect::<String>()
            ));
        }
    }
}

fn dispatch_escape(session: &mut CdpPipeSession, sid: &str) -> Result<(), String> {
    for event_type in ["keyDown", "keyUp"] {
        session.call(
            "Input.dispatchKeyEvent",
            Some(escape_key_event(event_type)),
            Some(sid),
        )?;
    }
    Ok(())
}

fn sanitize_url(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

fn pipe_error_class(error: &str) -> &'static str {
    if error.starts_with("pipe reply_loss") {
        "reply_loss"
    } else if error.starts_with("pipe parked_overflow") {
        "parked_overflow"
    } else if error.starts_with("pipe timeout") {
        "reply_timeout"
    } else if error.starts_with("cdp error") {
        "cdp_error"
    } else if error.starts_with("js error") {
        "js_exception"
    } else {
        "pipe_error"
    }
}

fn escape_key_event(event_type: &str) -> Value {
    json!({
        "type": event_type,
        "key": "Escape",
        "code": "Escape",
        "windowsVirtualKeyCode": 27,
        "nativeVirtualKeyCode": 27,
    })
}

/// 等 detour 把管道交出来 (webhelper 得先被拉起来).
fn wait_for_pipe(timeout: Duration) -> Option<DevToolsPipe> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(p) = crate::cef_debug::take_devtools_pipe() {
            return Some(p);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 管道版商店桥, 跑通后长驻, 不可用才返回 false.
pub fn run_store_pipe_loop(
    poll_every: Duration,
    make_js: &mut dyn FnMut() -> String,
    on_app: &mut dyn FnMut(StorePendingJob) -> Option<String>,
    on_log: &mut dyn FnMut(String),
    ready_timeout: Duration,
    mut panel: Option<&mut dyn PanelBridge>,
) -> bool {
    let mut panel_state = PanelState::default();
    let Some(pipe) = wait_for_pipe(ready_timeout) else {
        on_log("catalog_add=store_cdp pipe_absent (hook never handed one over)".into());
        return false;
    };
    let mut session = CdpPipeSession::new(pipe);

    // 管道到手不等于 CEF 就绪, 多试几次.
    let mut ready = false;
    let mut last_err = String::new();
    for _ in 0..20 {
        match session.targets() {
            Ok(_) => {
                ready = true;
                break;
            }
            Err(e) => last_err = e,
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !ready {
        on_log(format!("catalog_add=store_cdp pipe_dead {last_err}"));
        return false;
    }
    on_log("catalog_add=store_cdp pipe_up (no debug port opened)".into());

    let mut last_pages: usize = 0;
    let mut announced = false;
    let mut dead_rounds = 0u32;
    // 没商店页是常态, 只在刚进入时记一次.
    let mut zero_logged = false;
    loop {
        let js = make_js();
        let (r, mut targets) = poll_store_with_targets(&mut session, &js);
        if r.cdp_up {
            dead_rounds = 0;
            if !announced || r.store_pages != last_pages || r.injected > 0 {
                on_log(format!(
                    "catalog_add=store_cdp up store_pages={} injected={} via=pipe",
                    r.store_pages, r.injected
                ));
                announced = true;
                last_pages = r.store_pages;
            }
            if r.store_pages > 0 {
                zero_logged = false;
            }
            for note in &r.notes {
                if note.starts_with("cdp_store_pages=0") {
                    if !zero_logged {
                        on_log(format!("catalog_add={note}"));
                        zero_logged = true;
                    }
                } else {
                    on_log(format!("catalog_add={note}"));
                }
            }
            for job in r.pending_jobs {
                if let Some(js) = on_app(job) {
                    push_store_feedback_pipe(&mut session, &r.store_targets, &js, on_log);
                }
            }
            // 配置页搭同一趟车; 它出问题也不能连累入库那条路.
            if let Some(p) = panel.as_mut() {
                let on = p.enabled();
                if panel_state.should_run(on) {
                    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        poll_panel_pipe(
                            &mut session,
                            &mut targets,
                            &mut **p,
                            &mut panel_state,
                            on,
                            on_log,
                        );
                    }));
                    if ok.is_err() {
                        on_log("config_ui=poll_panic (bridge kept alive)".into());
                    }
                }
            }
        } else {
            dead_rounds += 1;
            // webhelper 崩了会重启, detour 会再递一根管道过来.
            if dead_rounds >= 10 {
                on_log("catalog_add=store_cdp pipe_lost (webhelper gone?), re-arming".into());
                match wait_for_pipe(Duration::from_secs(60)) {
                    Some(p) => {
                        session = CdpPipeSession::new(p);
                        dead_rounds = 0;
                        announced = false;
                    }
                    None => return true, // 只是 Steam 没了
                }
            }
        }
        std::thread::sleep(poll_every);
    }
}

fn unwrap_reply(v: &Value) -> Result<Value, String> {
    if let Some(err) = v.get("error") {
        return Err(format!("cdp error: {err}"));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// 读线程按 `\0` 切帧.
fn read_loop(
    pipe: &DevToolsPipe,
    reply_tx: &mpsc::SyncSender<Value>,
    counters: &PipeFrameCounters,
) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) | Err(_) => return, // 对端关了 = webhelper 没了
            Ok(n) => n,
        };
        acc.extend_from_slice(&buf[..n]);
        // 一次读可能带回多条消息, 全部切出来.
        while let Some(i) = acc.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = acc.drain(..=i).collect();
            let Ok(v) = serde_json::from_slice::<Value>(&frame[..i]) else {
                continue; // 坏帧丢掉, 不拖累后面的
            };
            if !dispatch_frame(v, reply_tx, counters) {
                return;
            }
        }
        // 对端不发 \0 就别无限涨.
        if acc.len() > 64 * 1024 * 1024 {
            return;
        }
    }
}

/// 返回 false 表示会话已关闭, 读线程应停止.
fn dispatch_frame(
    frame: Value,
    reply_tx: &mpsc::SyncSender<Value>,
    counters: &PipeFrameCounters,
) -> bool {
    if frame.get("id").is_none() {
        counters.dropped_events.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    match reply_tx.try_send(frame) {
        Ok(()) => true,
        Err(mpsc::TrySendError::Full(_)) => {
            counters.dropped_replies.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(mpsc::TrySendError::Disconnected(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_with_error_is_an_err() {
        let v = json!({"id": 1, "error": {"code": -32000, "message": "boom"}});
        assert!(unwrap_reply(&v).is_err());
    }

    #[test]
    fn reply_without_result_is_null_not_error() {
        let v = json!({"id": 1});
        assert_eq!(unwrap_reply(&v).unwrap(), Value::Null);
    }

    #[test]
    fn missing_target_fields_default_to_empty() {
        let t = json!({"targetId": "abc"});
        assert_eq!(str_field(&t, "targetId"), "abc");
        assert_eq!(str_field(&t, "url"), "");
    }

    #[test]
    fn escape_key_events_use_cdp_input_fields() {
        let down = escape_key_event("keyDown");
        let up = escape_key_event("keyUp");
        for event in [&down, &up] {
            assert_eq!(event["key"], "Escape");
            assert_eq!(event["code"], "Escape");
            assert_eq!(event["windowsVirtualKeyCode"], 27);
            assert_eq!(event["nativeVirtualKeyCode"], 27);
        }
        assert_eq!(down["type"], "keyDown");
        assert_eq!(up["type"], "keyUp");
    }

    #[test]
    fn event_flood_keeps_reply_deliverable() {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let counters = PipeFrameCounters::default();

        for _ in 0..128 {
            assert!(dispatch_frame(
                json!({"method": "Runtime.executionContextCreated"}),
                &reply_tx,
                &counters,
            ));
        }
        assert!(dispatch_frame(
            json!({"id": 7, "result": {}}),
            &reply_tx,
            &counters
        ));

        assert_eq!(counters.dropped_events.load(Ordering::Relaxed), 128);
        assert_eq!(
            reply_rx.recv_timeout(Duration::from_millis(100)).unwrap()["id"],
            7
        );
    }

    #[test]
    fn reply_overflow_is_counted_for_explicit_degradation() {
        let (reply_tx, _reply_rx) = mpsc::sync_channel(1);
        let counters = PipeFrameCounters::default();

        assert!(dispatch_frame(
            json!({"id": 1, "result": {}}),
            &reply_tx,
            &counters
        ));
        assert!(dispatch_frame(
            json!({"id": 2, "result": {}}),
            &reply_tx,
            &counters
        ));

        assert_eq!(counters.dropped_replies.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn diagnostics_strip_url_query_and_classify_reply_loss() {
        assert_eq!(
            sanitize_url("https://store.test/path?secret=value"),
            "https://store.test/path"
        );
        assert_eq!(
            pipe_error_class("pipe reply_loss: Runtime.evaluate"),
            "reply_loss"
        );
    }
}
