// SPDX-License-Identifier: AGPL-3.0-or-later

//! Host detection, used only to print the right "install LXD" hint.
//!
//! `coastnet` never installs or manages packages itself. It only needs the
//! `lxc` client on `PATH` and a reachable LXD daemon. This module turns
//! `/etc/os-release` into a package-manager command so the hint is not
//! hardcoded to one distribution.

use std::fs;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsRelease {
    pub id: String,
    pub id_like: String,
}

impl OsRelease {
    fn family(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str())
            .chain(self.id_like.split_whitespace())
            .filter(|value| !value.is_empty())
    }

    fn matches(&self, needle: &str) -> bool {
        self.family().any(|value| value == needle)
    }

    /// The command that installs LXD with this distro's package manager.
    pub fn install_command(&self) -> Option<&'static str> {
        // Check the more specific names before their `ID_LIKE` parents.
        if self.matches("nixos") {
            return Some("add `virtualisation.lxd.enable = true;` to configuration.nix");
        }
        if self.matches("ubuntu") {
            return Some("sudo snap install lxd");
        }
        if self.matches("debian") {
            return Some("sudo apt install lxd");
        }
        if self.matches("arch") || self.matches("cachyos") {
            return Some("sudo pacman -S --needed lxd");
        }
        if self.matches("fedora")
            || self.matches("rhel")
            || self.matches("centos")
            || self.matches("rocky")
            || self.matches("almalinux")
        {
            return Some("sudo dnf install lxd");
        }
        if self.matches("opensuse") || self.matches("suse") || self.matches("sles") {
            return Some("sudo zypper install lxd");
        }
        if self.matches("gentoo") {
            return Some("sudo emerge --ask app-containers/lxd");
        }
        if self.matches("alpine") {
            return Some("sudo apk add lxd");
        }
        None
    }
}

/// Parse the subset of `/etc/os-release` we need. Values may be quoted.
pub fn parse_os_release(text: &str) -> OsRelease {
    let mut release = OsRelease::default();

    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        match key.trim() {
            "ID" => release.id = value.to_ascii_lowercase(),
            "ID_LIKE" => release.id_like = value.to_ascii_lowercase(),
            _ => {}
        }
    }

    release
}

pub fn os_release() -> Option<OsRelease> {
    fs::read_to_string("/etc/os-release")
        .ok()
        .map(|text| parse_os_release(&text))
}

/// A one-line install hint, falling back to generic guidance.
pub fn install_hint() -> String {
    os_release()
        .and_then(|release| release.install_command())
        .map(str::to_string)
        .unwrap_or_else(|| {
            "install LXD with your distribution's package manager \
             (https://documentation.ubuntu.com/lxd/en/latest/installing/)"
                .to_string()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_values() {
        let release = parse_os_release("ID=cachyos\nID_LIKE=\"arch\"\n");
        assert_eq!(release.id, "cachyos");
        assert_eq!(release.id_like, "arch");
        assert!(release.matches("arch"));
    }

    #[test]
    fn picks_arch_and_cachyos() {
        let arch = parse_os_release("ID=arch\n");
        assert_eq!(arch.install_command(), Some("sudo pacman -S --needed lxd"));

        let cachyos = parse_os_release("ID=cachyos\nID_LIKE=arch\n");
        assert_eq!(
            cachyos.install_command(),
            Some("sudo pacman -S --needed lxd")
        );
    }

    #[test]
    fn prefers_ubuntu_snap() {
        let ubuntu = parse_os_release("ID=ubuntu\nID_LIKE=debian\n");
        assert_eq!(ubuntu.install_command(), Some("sudo snap install lxd"));
    }

    #[test]
    fn knows_gentoo_and_unknown() {
        assert_eq!(
            parse_os_release("ID=gentoo\n").install_command(),
            Some("sudo emerge --ask app-containers/lxd")
        );
        assert_eq!(parse_os_release("ID=plan9\n").install_command(), None);
    }
}
