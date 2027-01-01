//! 从 `/releases/latest` 的 3xx Location 里解出最新 tag.

use crate::error::UpdateError;
use crate::version::Version;

/// 禁重定向时 GitHub 返回 302, 从 Location 里取 tag 并校验格式.
pub fn latest_tag_from_redirect(location: Option<&str>) -> Result<String, UpdateError> {
    let location = location.ok_or(UpdateError::MissingTag)?;
    const MARKER: &str = "/SteamToolsProject/SteamTools/releases/tag/";
    let Some(pos) = location.find(MARKER) else {
        return Err(UpdateError::InvalidTag(location.to_owned()));
    };
    let tag = &location[pos + MARKER.len()..];
    let tag = tag.split(['?', '#']).next().unwrap_or(tag);
    if tag.is_empty() {
        return Err(UpdateError::InvalidTag(location.to_owned()));
    }
    // 只认 `vX.Y.Z`, 防 Location 被污染成任意路径.
    Version::parse(tag).ok_or_else(|| UpdateError::InvalidTag(location.to_owned()))?;
    Ok(tag.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_tag_from_github_redirect() {
        for suffix in ["", "?foo=1", "#assets"] {
            let location = format!("/SteamToolsProject/SteamTools/releases/tag/v0.2.0{suffix}");
            let tag = latest_tag_from_redirect(Some(&location)).unwrap();
            assert_eq!(tag, "v0.2.0", "{location}");
        }
    }

    #[test]
    fn rejects_missing_location() {
        assert!(matches!(
            latest_tag_from_redirect(None),
            Err(UpdateError::MissingTag)
        ));
    }

    #[test]
    fn rejects_unrelated_paths_and_invalid_tags() {
        for location in [
            "/login?return_to=/releases",
            "/SomeoneElse/SteamTools/releases/tag/v0.2.0",
            "/SteamToolsProject/SteamTools/releases/tag/random",
            "/SteamToolsProject/SteamTools/releases/tag/",
        ] {
            assert!(
                matches!(
                    latest_tag_from_redirect(Some(location)),
                    Err(UpdateError::InvalidTag(value)) if value == location
                ),
                "{location}"
            );
        }
    }
}
