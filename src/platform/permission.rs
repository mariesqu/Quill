//! The permission to read and control other apps. Only macOS has one.

use anyhow::Result;

/// A page of the system settings where the user can allow Quill something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // only macOS has them
pub enum SettingsPage {
    /// Reading and controlling other apps.
    Accessibility,
    /// Reading what other apps have copied.
    Pasteboard,
}

/// Something Quill is not allowed to do, in words for the user, and where they
/// can change that.
#[derive(Debug, Clone, PartialEq)]
pub struct Missing {
    pub page: SettingsPage,
    pub message: String,
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Missing {}

/// The page that helps against `error`, if there is one.
pub fn page_of(error: &anyhow::Error) -> Option<SettingsPage> {
    error.downcast_ref::<Missing>().map(|missing| missing.page)
}

#[derive(Debug, PartialEq)]
#[allow(dead_code)] // elsewhere it is always granted
pub enum Access {
    Granted,
    /// The system has just asked the user. Its question must stay in front.
    SystemAsks,
    Missing(Missing),
}

/// `Err` tells the user what to do when the permission is missing.
/// Never shows a prompt.
#[allow(dead_code)] // only the macOS backend has to ask
pub fn check() -> Result<()> {
    imp::check()
}

/// Whether Quill has the permission now. The first time it is missing, the
/// system asks the user. Call it when they have asked for something that needs
/// the permission.
pub fn request() -> Access {
    imp::request()
}

/// Show `page` in the system settings.
pub fn open_page(page: SettingsPage) -> Result<()> {
    imp::open_page(page)
}

#[cfg(target_os = "macos")]
mod imp {
    use anyhow::Result;

    use super::{Access, Missing, SettingsPage};
    use crate::platform::macos::{ax, system_settings};

    pub fn check() -> Result<()> {
        if ax::is_trusted() {
            return Ok(());
        }
        Err(missing().into())
    }

    pub fn request() -> Access {
        access(ax::is_trusted, ax::ask_once)
    }

    /// The rules of `request`, apart from the system.
    pub(super) fn access(is_trusted: impl Fn() -> bool, ask_once: impl FnOnce() -> bool) -> Access {
        if is_trusted() {
            Access::Granted
        } else if ask_once() {
            Access::SystemAsks
        } else if is_trusted() {
            Access::Granted
        } else {
            Access::Missing(missing())
        }
    }

    fn missing() -> Missing {
        let place = system_settings::accessibility_page();
        Missing {
            page: SettingsPage::Accessibility,
            message: format!(
                "System Settings > Privacy & Security > {place}: turn on Quill, \
                 so that it can read and replace text"
            ),
        }
    }

    pub fn open_page(page: SettingsPage) -> Result<()> {
        system_settings::open(page)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use anyhow::Result;

    use super::{Access, SettingsPage};

    pub fn check() -> Result<()> {
        Ok(())
    }

    pub fn request() -> Access {
        Access::Granted
    }

    pub fn open_page(_page: SettingsPage) -> Result<()> {
        anyhow::bail!("this system has no such page")
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::cell::Cell;

    use super::imp::access;
    use super::*;

    #[test]
    fn the_system_asks_first_and_only_then_the_card_says_where() {
        assert_eq!(access(|| false, || true), Access::SystemAsks);
        let Access::Missing(missing) = access(|| false, || false) else {
            panic!("the system asks only once");
        };
        assert_eq!(missing.page, SettingsPage::Accessibility);
        let place = "System Settings > Privacy & Security > ";
        assert!(missing.message.starts_with(place), "{missing}");
        let error = anyhow::Error::from(missing).context("while pasting");
        assert_eq!(page_of(&error), Some(SettingsPage::Accessibility));
        assert_eq!(page_of(&anyhow::anyhow!("something else")), None);
    }

    #[test]
    fn a_permission_that_was_just_given_counts_at_once() {
        let trusted = Cell::new(false);
        let ask = || access(|| trusted.get(), || false);
        assert!(matches!(ask(), Access::Missing(_)));
        trusted.set(true);
        assert_eq!(ask(), Access::Granted);
        let no_question = || panic!("there is nothing to ask");
        assert_eq!(access(|| true, no_question), Access::Granted);
    }
}
