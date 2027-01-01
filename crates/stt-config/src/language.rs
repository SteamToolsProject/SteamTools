/// Windows 传入 BCP 47 标签, Steam 定义使用 Steamworks 语言名.
pub fn steam_languages(locale: &str) -> &'static [&'static str] {
    let tag = locale.to_ascii_lowercase();
    let mut parts = tag.split(['-', '_']);
    let lang = parts.next().unwrap_or_default();
    let has = |value: &str| parts.clone().any(|part| part == value);
    let latam = || {
        parts
            .clone()
            .any(|p| p == "419" || (p.len() == 2 && p != "es" && p != "gq"))
    };
    match lang {
        "zh" if has("hant") || (!has("hans") && (has("tw") || has("hk") || has("mo"))) => {
            &["tchinese", "schinese"]
        }
        "zh" => &["schinese", "tchinese"],
        "pt" if has("br") => &["brazilian", "portuguese"],
        "pt" => &["portuguese", "brazilian"],
        "es" if latam() => &["latam", "spanish"],
        "es" => &["spanish", "latam"],
        "ar" => &["arabic"],
        "bg" => &["bulgarian"],
        "cs" => &["czech"],
        "da" => &["danish"],
        "de" => &["german"],
        "el" => &["greek"],
        "en" => &["english"],
        "fi" => &["finnish"],
        "fr" => &["french"],
        "hu" => &["hungarian"],
        "id" => &["indonesian"],
        "it" => &["italian"],
        "ja" => &["japanese"],
        "ko" => &["koreana", "korean"],
        "ms" => &["malay"],
        "nb" | "nn" | "no" => &["norwegian"],
        "nl" => &["dutch"],
        "pl" => &["polish"],
        "ro" => &["romanian"],
        "ru" => &["russian"],
        "sv" => &["swedish"],
        "th" => &["thai"],
        "tr" => &["turkish"],
        "uk" => &["ukrainian"],
        "vi" => &["vietnamese"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_locales_keep_preference_order_and_regional_variants() {
        assert_eq!(steam_languages("zh-Hant"), ["tchinese", "schinese"]);
        assert_eq!(steam_languages("zh-CN"), ["schinese", "tchinese"]);
        assert!(steam_languages("xx").is_empty());
        for (tag, first) in [
            ("zh-Hans-HK", "schinese"),
            ("zh-SG", "schinese"),
            ("zh_TW", "tchinese"),
            ("zh-HK", "tchinese"),
            ("pt-BR", "brazilian"),
            ("pt-PT", "portuguese"),
            ("es-MX", "latam"),
            ("es-419", "latam"),
            ("es-ES", "spanish"),
            ("ko-KR", "koreana"),
            ("nb-NO", "norwegian"),
        ] {
            assert_eq!(steam_languages(tag)[0], first);
        }
    }
}
