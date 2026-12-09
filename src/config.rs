// SPDX-License-Identifier: AGPL-3.0-or-later

//! `coastnet.toml` parsing and path resolution.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::backend::ResolvedMount;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default = "default_backend")]
    pub backend: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub nesting: bool,
    #[serde(default = "default_true")]
    pub mount_project: bool,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub provision: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default)]
    pub cpu: Option<u32>,
    #[serde(default)]
    pub memory: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    #[serde(default = "default_shell")]
    pub shell: String,
    #[serde(default = "default_groups")]
    pub groups: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub source: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub shift: bool,
    #[serde(default)]
    pub readonly: bool,
}

/// A manifest plus its resolved location and derived instance name.
#[derive(Debug, Clone)]
pub struct Config {
    pub manifest: Manifest,
    pub base_dir: PathBuf,
    pub name: String,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read {} (run `coastnet init` to create a manifest)",
                path.display()
            )
        })?;
        let manifest: Manifest =
            toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))?;

        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let absolute = fs::canonicalize(&absolute).unwrap_or(absolute);
        let base_dir = absolute
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();

        let directory = base_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("dev");
        let raw_name = manifest
            .name
            .clone()
            .unwrap_or_else(|| default_name_for_dir(directory));
        let name = sanitize_name(&raw_name);
        if name.is_empty() {
            bail!("could not derive a container name from `{raw_name}`");
        }

        Ok(Self {
            manifest,
            base_dir,
            name,
        })
    }

    pub fn image(&self) -> String {
        self.manifest.image.clone().unwrap_or_else(default_image)
    }

    pub fn mounts(&self) -> Result<Vec<ResolvedMount>> {
        if self.manifest.mounts.is_empty() {
            if !self.manifest.mount_project {
                return Ok(Vec::new());
            }

            let source = fs::canonicalize(&self.base_dir)
                .with_context(|| format!("failed to resolve {}", self.base_dir.display()))?;
            return Ok(vec![ResolvedMount {
                source,
                path: "/workspace".to_string(),
                shift: true,
                readonly: false,
            }]);
        }

        let mut mounts = Vec::with_capacity(self.manifest.mounts.len());
        for mount in &self.manifest.mounts {
            if !mount.path.starts_with('/') {
                bail!("mount path must be absolute: {}", mount.path);
            }

            let source = PathBuf::from(&mount.source);
            let source = if source.is_absolute() {
                source
            } else {
                self.base_dir.join(source)
            };
            let source = fs::canonicalize(&source)
                .with_context(|| format!("mount source does not exist: {}", source.display()))?;

            mounts.push(ResolvedMount {
                source,
                path: mount.path.clone(),
                shift: mount.shift,
                readonly: mount.readonly,
            });
        }

        Ok(mounts)
    }
}

/// LXD instance names: lowercase alphanumerics and hyphens, starting with a
/// letter, at most 63 characters. This keeps arbitrary directory names usable.
pub fn sanitize_name(raw: &str) -> String {
    let mut name = String::new();
    let mut previous_dash = false;

    for character in raw.chars() {
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_lowercase());
            previous_dash = false;
        } else if !previous_dash && !name.is_empty() {
            name.push('-');
            previous_dash = true;
        }
    }

    while name.ends_with('-') {
        name.pop();
    }

    if name.is_empty() {
        name.push_str("dev");
    }

    if !name.starts_with(|character: char| character.is_ascii_lowercase()) {
        name.insert_str(0, "c-");
    }

    if name.len() > 63 {
        name.truncate(63);
        while name.ends_with('-') {
            name.pop();
        }
    }

    name
}

pub fn default_name_for_dir(directory: &str) -> String {
    let base = sanitize_name(directory);
    if base.starts_with("coastnet-") {
        base
    } else {
        sanitize_name(&format!("coastnet-{base}"))
    }
}

pub fn default_image() -> String {
    // The free community image server only serves Incus-format tarballs, so the
    // LXD backend imports them locally through the `community:` bridge.
    format!(
        "community:gentoo/current/{}/systemd",
        crate::image::host_arch()
    )
}

fn default_backend() -> String {
    "lxd".to_string()
}

fn default_true() -> bool {
    true
}

fn default_shell() -> String {
    "/bin/bash".to_string()
}

fn default_groups() -> Vec<String> {
    vec!["wheel".to_string(), "users".to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_name("My Project!"), "my-project");
        assert_eq!(sanitize_name("---"), "dev");
        assert_eq!(sanitize_name("9lives"), "c-9lives");
        assert_eq!(sanitize_name("a".repeat(100).as_str()).len(), 63);
    }

    #[test]
    fn parses_minimal_manifest() {
        let manifest: Manifest = toml::from_str("nesting = true\n").unwrap();
        assert!(manifest.nesting);
        assert_eq!(manifest.backend, "lxd");
        assert!(manifest.mount_project);
        assert!(manifest.provision.is_empty());
    }

    #[test]
    fn parses_user_defaults() {
        let manifest: Manifest = toml::from_str("[user]\nname = \"dev\"\n").unwrap();
        let user = manifest.user.unwrap();
        assert_eq!(user.shell, "/bin/bash");
        assert_eq!(user.groups, vec!["wheel", "users"]);
    }

    #[test]
    fn derives_default_names() {
        assert_eq!(default_name_for_dir("My Project"), "coastnet-my-project");
        assert_eq!(default_name_for_dir("coastnet-demo"), "coastnet-demo");
    }

    #[test]
    fn parses_the_init_template() {
        let text = include_str!("../templates/coastnet.toml").replace("{{NAME}}", "coastnet-test");
        let manifest: Manifest = toml::from_str(&text).unwrap();
        assert_eq!(manifest.name.as_deref(), Some("coastnet-test"));
        assert_eq!(manifest.backend, "lxd");
        assert_eq!(manifest.user.unwrap().name, "dev");
    }

    #[test]
    fn parses_the_shipped_manifest() {
        let text = include_str!("../coastnet.toml");
        let manifest: Manifest = toml::from_str(text).unwrap();
        assert!(manifest.nesting);
        assert_eq!(manifest.name.as_deref(), Some("coastnet-dev"));
        assert!(!manifest.provision.is_empty());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Manifest>("nope = 1\n").is_err());
    }
}
