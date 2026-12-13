//! 诊断: 跑一次 CDP 轮询并打印结果.
//! --force 先删已有按钮再挂.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let force = args.iter().any(|a| a == "--force");

    let mut js = String::new();
    if force {
        js.push_str(
            r#"(function(){var b=document.querySelector("[data-stt-store-btn]");if(b&&b.remove)b.remove();})();"#,
        );
    }
    js.push_str(&stt_steamui::cdp_store_inject_js());

    let r = stt_steamui::poll_store_cdp("127.0.0.1:8080", &js);
    println!(
        "cdp_up={} store_pages={} injected={} force={force}",
        r.cdp_up, r.store_pages, r.injected
    );
    println!("pending={:?}", r.pending_app_ids);
    for n in &r.notes {
        println!("note: {n}");
    }
}
