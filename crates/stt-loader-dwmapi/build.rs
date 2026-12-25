// 生成 dwmapi.def: 固定导出名与序号, 函数体在 lib.rs 里转发到系统 dwmapi.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }

    let named: &[(&str, u16)] = &[
        ("DllCanUnloadNow", 111),
        ("DllGetClassObject", 115),
        ("DwmAttachMilContent", 116),
        ("DwmDefWindowProc", 117),
        ("DwmDetachMilContent", 118),
        ("DwmEnableBlurBehindWindow", 119),
        ("DwmEnableComposition", 102),
        ("DwmEnableMMCSS", 120),
        ("DwmExtendFrameIntoClientArea", 121),
        ("DwmFlush", 122),
        ("DwmGetColorizationColor", 123),
        ("DwmGetCompositionTimingInfo", 125),
        ("DwmGetGraphicsStreamClient", 126),
        ("DwmGetGraphicsStreamTransformHint", 129),
        ("DwmGetTransportAttributes", 130),
        ("DwmGetUnmetTabRequirements", 133),
        ("DwmGetWindowAttribute", 134),
        ("DwmInvalidateIconicBitmaps", 149),
        ("DwmIsCompositionEnabled", 188),
        ("DwmModifyPreviousDxFrameDuration", 189),
        ("DwmQueryThumbnailSourceSize", 190),
        ("DwmRegisterThumbnail", 191),
        ("DwmRenderGesture", 192),
        ("DwmSetDxFrameDuration", 193),
        ("DwmSetIconicLivePreviewBitmap", 194),
        ("DwmSetIconicThumbnail", 195),
        ("DwmSetPresentParameters", 196),
        ("DwmSetWindowAttribute", 197),
        ("DwmShowContact", 198),
        ("DwmTetherContact", 199),
        ("DwmTetherTextContact", 156),
        ("DwmTransitionOwnedWindow", 200),
        ("DwmUnregisterThumbnail", 201),
        ("DwmUpdateThumbnailProperties", 202),
        ("DwmpAllocateSecurityDescriptor", 136),
        ("DwmpDxGetWindowSharedSurface", 100),
        ("DwmpDxUpdateWindowSharedSurface", 101),
        ("DwmpDxgiIsThreadDesktopComposited", 128),
        ("DwmpEnableDDASupport", 143),
        ("DwmpFreeSecurityDescriptor", 137),
        ("DwmpGetColorizationParameters", 127),
        ("DwmpRenderFlick", 135),
        ("DwmpSetColorizationParameters", 131),
        ("DwmpUpdateProxyWindowForCapture", 183),
    ];

    let mut def = String::from("LIBRARY \"dwmapi\"\nEXPORTS\n");
    for (name, ord) in named {
        def.push_str(&format!("    {name} @{ord}\n"));
    }

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let def_path = std::path::Path::new(&out_dir).join("dwmapi.def");
    std::fs::write(&def_path, def).expect("write dwmapi.def");
    println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());
}
