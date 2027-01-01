//! 更新组件清单: 宿主必需, loader 只在 Steam 根目录已存在时更新.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    Host,
    Loader,
}

#[derive(Debug, Clone, Copy)]
pub struct ComponentSpec {
    pub name: &'static str,
    pub kind: ComponentKind,
    /// 发布清单必须列出该组件.
    pub required: bool,
    pub max_bytes: usize,
    pub required_exports: &'static [&'static str],
    pub min_exports: usize,
}

const DWMAPI_REQUIRED_EXPORTS: &[&str] = &[
    "DllCanUnloadNow",
    "DllGetClassObject",
    "DwmAttachMilContent",
    "DwmDefWindowProc",
    "DwmDetachMilContent",
    "DwmEnableBlurBehindWindow",
    "DwmEnableComposition",
    "DwmEnableMMCSS",
    "DwmExtendFrameIntoClientArea",
    "DwmFlush",
    "DwmGetColorizationColor",
    "DwmGetCompositionTimingInfo",
    "DwmGetGraphicsStreamClient",
    "DwmGetGraphicsStreamTransformHint",
    "DwmGetTransportAttributes",
    "DwmGetUnmetTabRequirements",
    "DwmGetWindowAttribute",
    "DwmInvalidateIconicBitmaps",
    "DwmIsCompositionEnabled",
    "DwmModifyPreviousDxFrameDuration",
    "DwmQueryThumbnailSourceSize",
    "DwmRegisterThumbnail",
    "DwmRenderGesture",
    "DwmSetDxFrameDuration",
    "DwmSetIconicLivePreviewBitmap",
    "DwmSetIconicThumbnail",
    "DwmSetPresentParameters",
    "DwmSetWindowAttribute",
    "DwmShowContact",
    "DwmTetherContact",
    "DwmTetherTextContact",
    "DwmTransitionOwnedWindow",
    "DwmUnregisterThumbnail",
    "DwmUpdateThumbnailProperties",
    "DwmpAllocateSecurityDescriptor",
    "DwmpDxGetWindowSharedSurface",
    "DwmpDxUpdateWindowSharedSurface",
    "DwmpDxgiIsThreadDesktopComposited",
    "DwmpEnableDDASupport",
    "DwmpFreeSecurityDescriptor",
    "DwmpGetColorizationParameters",
    "DwmpRenderFlick",
    "DwmpSetColorizationParameters",
    "DwmpUpdateProxyWindowForCapture",
];

const XINPUT_REQUIRED_EXPORTS: &[&str] = &[
    "XInputEnable",
    "XInputGetAudioDeviceIds",
    "XInputGetBatteryInformation",
    "XInputGetCapabilities",
    "XInputGetKeystroke",
    "XInputGetState",
    "XInputSetState",
];

pub const COMPONENTS: [ComponentSpec; 3] = [
    ComponentSpec {
        name: crate::HOST_FILE_NAME,
        kind: ComponentKind::Host,
        required: true,
        max_bytes: 16 * 1024 * 1024,
        required_exports: &[],
        min_exports: 0,
    },
    ComponentSpec {
        name: crate::DWMAPI_FILE_NAME,
        kind: ComponentKind::Loader,
        required: false,
        max_bytes: 4 * 1024 * 1024,
        required_exports: DWMAPI_REQUIRED_EXPORTS,
        min_exports: DWMAPI_REQUIRED_EXPORTS.len(),
    },
    ComponentSpec {
        name: crate::XINPUT_FILE_NAME,
        kind: ComponentKind::Loader,
        required: false,
        max_bytes: 4 * 1024 * 1024,
        required_exports: XINPUT_REQUIRED_EXPORTS,
        // 7 个命名导出 + 7 个 NONAME 序号 (100-104, 108, 109).
        min_exports: XINPUT_REQUIRED_EXPORTS.len() + 7,
    },
];
