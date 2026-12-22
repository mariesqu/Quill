//! The permission to read and control other apps. Only macOS has one.

use anyhow::Result;

/// `Err` tells the user what to do when the permission is missing.
/// Never shows a prompt.
#[allow(dead_code)] // only the macOS backend has to ask
pub fn check() -> Result<()> {
    imp::check()
}

/// Like [`check`], and shows the system prompt the first time it is missing.
/// Call it when the user has asked for something that needs the permission.
pub fn request() -> Result<()> {
    imp::request()
}

#[cfg(target_os = "macos")]
mod imp {
    use anyhow::{bail, Result};

    use crate::platform::macos::ax;

    pub fn check() -> Result<()> {
        explain(ax::is_trusted())
    }

    pub fn request() -> Result<()> {
        explain(ax::is_trusted_or_prompt_once())
    }

    pub(super) fn explain(trusted: bool) -> Result<()> {
        if !trusted {
            // The place comes first: the toast cuts long messages off.
            bail!(
                "System Settings > Privacy & Security > Accessibility: turn on Quill, \
                 so that it can read and replace text"
            );
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use anyhow::Result;

    pub fn check() -> Result<()> {
        Ok(())
    }

    pub fn request() -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn a_missing_permission_names_the_settings_page() {
        assert!(super::imp::explain(true).is_ok());
        let message = super::imp::explain(false).unwrap_err().to_string();
        assert!(message.starts_with("System Settings > Privacy & Security > Accessibility"));
    }
}
