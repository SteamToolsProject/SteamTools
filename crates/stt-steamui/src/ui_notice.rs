//! Steam 内 UI 提示: 导出完成等需要用户确认的弹窗.

use crate::ui_kit::{ui_modal_js, UiAction, UiIntent, UiModal, UiTone};

/// 由宿主投递到 Steam 界面的一次性提示.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNotice {
    pub app_id: u32,
    pub title: String,
    /// 正文主标题, 例如游戏名.
    pub headline: String,
    /// 补充说明, 例如来源与保存结果.
    pub subtitle: String,
    /// 导出文件路径.
    pub path: String,
    /// 统计标签.
    pub meta: Vec<String>,
    /// 缺少密钥 / manifest 等提示; 为空不显示.
    pub warning: String,
}

/// 在可见的 Steam 窗口里显示导出完成弹窗.
///
/// 点「打开文件夹」会向宿主发 `open_export_folder` 意图; 点「关闭」/Esc/遮罩只关弹窗.
pub fn export_done_notice_js(notice: &UiNotice) -> String {
    let tone = if notice.warning.is_empty() {
        UiTone::Success
    } else {
        UiTone::Warning
    };
    let mut modal = UiModal::new("stt-export-notice", tone, notice.title.clone())
        .headline(notice.headline.clone())
        .subtitle(notice.subtitle.clone())
        .meta(notice.meta.clone())
        .action(UiAction::new("关闭").secondary())
        .action(
            UiAction::new("打开文件夹")
                .primary()
                .intent(UiIntent::new("open_export_folder").with_app(notice.app_id)),
        );
    if !notice.path.is_empty() {
        modal = modal.code("导出位置", notice.path.clone());
    }
    if !notice.warning.is_empty() {
        modal = modal.warning(notice.warning.clone());
    }
    ui_modal_js(&modal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_notice() -> UiNotice {
        UiNotice {
            app_id: 730,
            title: "导出完成".into(),
            headline: "Counter-Strike 2".into(),
            subtitle: "清单包已保存 · 本机 Steam 数据".into(),
            path: r#"E:\Steam\x.zip"#.into(),
            meta: vec!["2 个 manifest".into(), "2 个本机密钥".into()],
            warning: "缺少密钥: 999".into(),
        }
    }

    #[test]
    fn export_notice_escapes_text_and_reports_action() {
        let js = export_done_notice_js(&sample_notice());
        assert!(js.contains("导出完成"));
        assert!(js.contains(r#""code":"E:\\Steam\\x.zip""#));
        assert!(js.contains(r#""warning":"缺少密钥: 999""#));
        assert!(js.contains(r#""kind":"open_export_folder""#));
        assert!(js.contains(r#""app_id":730"#));
        assert!(js.contains("打开文件夹"));
        assert!(js.contains("关闭"));
        assert!(js.contains("#0072c6"));
        assert!(js.contains("#1a1a1a"));
        // 走统一弹窗套件.
        assert!(js.contains("window.__STTUI.modal("));
        assert!(js.contains(r#""tone":"warning""#));
    }

    #[test]
    fn export_notice_without_warning_uses_success_tone() {
        let mut notice = sample_notice();
        notice.warning.clear();
        let js = export_done_notice_js(&notice);
        assert!(js.contains(r#""tone":"success""#));
        assert!(!js.contains(r#""warning""#));
    }
}
