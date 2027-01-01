//! 每个进程只运行一个游戏的 Steamworks 会话.

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some("--achievements".as_ref()) {
        std::process::exit(stt_steamclient::run_achievement_helper());
    }
    std::process::exit(stt_steamclient::run_connect_helper());
}
