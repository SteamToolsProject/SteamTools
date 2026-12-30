use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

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
