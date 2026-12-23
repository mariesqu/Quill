//! The pages of System Settings, which change their name and address between
//! versions of macOS.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use anyhow::{bail, Result};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSString;

use super::main_thread;
use crate::platform::permission::SettingsPage;

extern "C" {
    fn sysctlbyname(
        name: *const c_char,
        old: *mut c_void,
        old_size: *mut usize,
        new: *mut c_void,
        new_size: usize,
    ) -> c_int;
}

/// The first number of the version, or 0 if the system does not say.
///
/// Not from `NSProcessInfo`: it tells an app that was built with an older SDK
/// an older version.
fn major_version() -> u32 {
    let mut text = [0u8; 32];
    let mut size = text.len();
    // SAFETY: the name ends with a zero, `size` is the size of `text`, and
    // nothing is set.
    let status = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            text.as_mut_ptr().cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    let text = if status == 0 { &text[..size] } else { &[] };
    let digits = text.iter().take_while(|c| c.is_ascii_digit());
    digits.fold(0, |number, digit| number * 10 + u32::from(digit - b'0'))
}

/// What this system calls the page of the permission to control other apps.
pub fn accessibility_page() -> &'static str {
    accessibility_page_of(major_version())
}

fn accessibility_page_of(major: u32) -> &'static str {
    if major >= 27 {
        "Device Control and Data Access"
    } else {
        "Accessibility"
    }
}

/// The addresses to try, the best one first.
fn addresses(page: SettingsPage, major: u32) -> Vec<String> {
    let name = match page {
        SettingsPage::Accessibility => "Privacy_Accessibility",
        SettingsPage::Pasteboard => "Privacy_Pasteboard",
    };
    let new = "com.apple.settings.PrivacySecurity.extension";
    let old = "com.apple.preference.security";
    // System Settings took the place of System Preferences in macOS 13.
    let apps = if major >= 13 { &[new, old][..] } else { &[old] };
    let address = |app: &&str| format!("x-apple.systempreferences:{app}?{name}");
    apps.iter().map(address).collect()
}

pub fn open(page: SettingsPage) -> Result<()> {
    for address in addresses(page, major_version()) {
        let text = address.clone();
        let opened = main_thread::run(move |_| {
            let text = NSString::from_str(&text);
            // SAFETY: both methods take and return what is declared here.
            unsafe {
                let url: Option<Retained<AnyObject>> =
                    msg_send![class!(NSURL), URLWithString: &*text];
                url.is_some_and(|url| msg_send![&*NSWorkspace::sharedWorkspace(), openURL: &*url])
            }
        })?;
        if opened {
            return Ok(());
        }
        tracing::warn!("macOS does not open {address}");
    }
    bail!("open System Settings > Privacy & Security yourself")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_has_the_name_of_the_running_system() {
        for (major, name) in [
            (0, "Accessibility"),
            (12, "Accessibility"),
            (26, "Accessibility"),
            (27, "Device Control and Data Access"),
            (28, "Device Control and Data Access"),
        ] {
            assert_eq!(accessibility_page_of(major), name, "{major}");
        }
        let output = std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .unwrap();
        let version = String::from_utf8(output.stdout).unwrap();
        let major = version.split('.').next().unwrap().trim();
        assert_eq!(major_version().to_string(), major);
    }

    #[test]
    fn the_button_opens_the_page_itself() {
        let old = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
        let new = "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension\
                   ?Privacy_Accessibility";
        assert_eq!(addresses(SettingsPage::Accessibility, 27), [new, old]);
        assert_eq!(addresses(SettingsPage::Accessibility, 13), [new, old]);
        assert_eq!(addresses(SettingsPage::Accessibility, 12), [old]);
        let clipboard = &addresses(SettingsPage::Pasteboard, 27)[0];
        assert!(clipboard.ends_with("extension?Privacy_Pasteboard"));
    }
}
