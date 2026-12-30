//! 联机组网辅助进程: 在 Steam 客户端进程外运行 Steamworks API.

fn main() {
    std::process::exit(stt_steamclient::run_connect_helper());
}
