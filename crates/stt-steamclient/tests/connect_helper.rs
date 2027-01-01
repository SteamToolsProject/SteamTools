use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use stt_steamclient::{
    configure_connect, connect_start_with_helper, connect_status, set_connect_helper_path,
    ConnectConfig, ConnectStatus,
};

#[test]
fn preparation_only_runs_when_enabled_and_reports_errors_without_starting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.exe");
    set_connect_helper_path(Some(path.clone()));
    configure_connect(ConnectConfig::default());
    assert!(connect_start_with_helper(|_| panic!("disabled")).is_err());
    assert!(matches!(connect_status(), ConnectStatus::Disabled));

    let enabled = ConnectConfig {
        enabled: true,
        ..Default::default()
    };
    configure_connect(enabled.clone());
    let result = connect_start_with_helper(|helper| {
        assert_eq!(helper, path);
        Err("component unavailable".to_owned())
    });
    assert_eq!(result.unwrap_err(), "component unavailable");
    assert!(matches!(connect_status(), ConnectStatus::Failed(e) if e == "component unavailable"));

    configure_connect(enabled);
    let result = connect_start_with_helper(|helper| {
        configure_connect(ConnectConfig::default());
        std::fs::write(helper, []).unwrap();
        Ok(Vec::new())
    });
    assert_eq!(result.unwrap_err(), "工具未启用");
    assert!(matches!(connect_status(), ConnectStatus::Disabled));
    set_connect_helper_path(None);
}

#[test]
fn connect_helper_reports_disabled_start_and_failed_leave_over_stdio() {
    // 不传端口且禁用联机, 只检验助手进程的命令和回执, 不初始化 Steam.
    let mut child = Command::new(env!("CARGO_BIN_EXE_stt-connect-helper"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for command in [
        json!({
            "cmd": "configure", "id": 1, "enabled": false, "mode": "tcp",
            "bind_port": 8888, "local_port": 25565, "remote_port": 25565,
            "room_name": "offline", "publish": false
        }),
        json!({"cmd": "start", "id": 2}),
        json!({"cmd": "leave_lobby", "id": 3}),
        json!({"cmd": "shutdown", "id": 4}),
    ] {
        writeln!(input, "{command}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(replies.len(), 4);
    let expected = [(1, true), (2, false), (3, false), (4, true)];
    for (reply, (id, ok)) in replies.iter().zip(expected) {
        assert_eq!(reply["kind"], "reply");
        assert_eq!(reply["id"], id);
        assert_eq!(reply["ok"], ok);
        if !ok {
            assert!(!reply["error"].as_str().unwrap().is_empty());
        }
    }
}

#[test]
fn achievement_helper_rejects_mismatched_app_before_loading_steam() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stt-connect-helper"))
        .arg("--achievements")
        .env("SteamAppId", "42")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &stt_steamclient::AchievementRequest::read(11),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["Err"], "成就请求与游戏不匹配");
}
