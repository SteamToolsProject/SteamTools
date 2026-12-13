//! CheckAppOwnership 出参改写策略, 纯逻辑不碰内存.

use stt_core::AppId;

use crate::layout::{APP_RELEASE_STATE_RELEASED, INJECTED_PACKAGE_ID};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipRewrite {
    /// 不在配置里, 保持原结果.
    LeaveOriginal,
    /// 真拥有且包数大于 1, 只保证 Released 状态.
    MarkSteamOwned,
    /// 伪造拥有, 用注入的 package 0.
    ForgeInjected,
}

/// 真拥有且包数大于 1 时只标记, 其余配置内 app 走伪造.
pub fn decide_ownership_rewrite(
    configured: bool,
    original_owned: bool,
    exist_in_package_nums: u32,
) -> OwnershipRewrite {
    if !configured {
        return OwnershipRewrite::LeaveOriginal;
    }
    if original_owned && exist_in_package_nums > 1 {
        OwnershipRewrite::MarkSteamOwned
    } else {
        OwnershipRewrite::ForgeInjected
    }
}

/// 伪造拥有时要写入的字段.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgedOwnershipFields {
    pub package_id: u32,
    pub release_state: u32,
    pub owns_license: bool,
    pub free_license: bool,
}

impl ForgedOwnershipFields {
    pub const fn injected() -> Self {
        Self {
            package_id: INJECTED_PACKAGE_ID,
            release_state: APP_RELEASE_STATE_RELEASED,
            owns_license: true,
            // 置 false, 避免家庭共享时藏掉库条目.
            free_license: false,
        }
    }
}

pub fn app_is_configured(is_owned: bool, has_depot_key: bool) -> bool {
    is_owned || has_depot_key
}

pub fn configured_in_rules(rules: &stt_core::AppRules, app_id: AppId) -> bool {
    app_is_configured(rules.is_owned(app_id), rules.app_has_depot_key(app_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stt_core::{AppRules, CatalogBundle};

    #[test]
    fn non_configured_leaves_original() {
        assert_eq!(
            decide_ownership_rewrite(false, true, 9),
            OwnershipRewrite::LeaveOriginal
        );
    }

    #[test]
    fn real_multi_package_marks_owned() {
        assert_eq!(
            decide_ownership_rewrite(true, true, 2),
            OwnershipRewrite::MarkSteamOwned
        );
    }

    #[test]
    fn forge_when_not_really_owned() {
        assert_eq!(
            decide_ownership_rewrite(true, false, 0),
            OwnershipRewrite::ForgeInjected
        );
        assert_eq!(
            decide_ownership_rewrite(true, true, 1),
            OwnershipRewrite::ForgeInjected
        );
        assert_eq!(
            ForgedOwnershipFields::injected(),
            ForgedOwnershipFields {
                package_id: 0,
                release_state: 4,
                owns_license: true,
                free_license: false,
            }
        );
    }

    #[test]
    fn rules_owned_or_key_counts() {
        let mut rules = AppRules::new();
        assert!(!configured_in_rules(&rules, 1));
        rules.add_app(1);
        assert!(configured_in_rules(&rules, 1));
        let mut rules2 = AppRules::new();
        let mut bundle = CatalogBundle::default();
        bundle.app_depots.insert(2, vec![20]);
        bundle.depot_keys.insert(20, "ab".into());
        rules2.apply_catalog_bundle(&bundle);
        assert!(configured_in_rules(&rules2, 2));
    }
}
