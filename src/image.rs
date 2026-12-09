// SPDX-License-Identifier: AGPL-3.0-or-later

//! Community image resolution and download.
//!
//! The free image server at <https://images.linuxcontainers.org> now publishes
//! **Incus-format** images (`incus.tar.xz` + `root.tar.xz`). LXD cannot launch
//! those through its simplestreams client, but it *can* import the tarballs
//! directly with `lxc image import`. This module resolves a friendly reference
//! like `community:gentoo/current/amd64/systemd` against the simplestreams
//! index and downloads the two tarballs so the backend can import them.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// The free, community-run image server (Linux Containers project).
pub const COMMUNITY_SERVER: &str = "https://images.linuxcontainers.org";

/// Prefix marking a manifest image as a community simplestreams reference.
pub const COMMUNITY_SCHEME: &str = "community:";

/// Whether an `image = "..."` value should go through the community bridge.
pub fn is_community(reference: &str) -> bool {
    reference.starts_with(COMMUNITY_SCHEME)
}

/// A resolved community image, ready to download and import.
#[derive(Debug, Clone)]
pub struct ResolvedImage {
    /// LXD-safe alias to import the image under.
    pub alias: String,
    /// URL of the metadata tarball (`incus.tar.xz` or `lxd.tar.xz`).
    pub metadata_url: String,
    /// URL of the root filesystem tarball (`root.tar.xz`).
    pub rootfs_url: String,
    /// Simplestreams version (a timestamp such as `20261208_16:07`).
    pub version: String,
    /// Expected metadata tarball size, used to validate cached downloads.
    pub metadata_size: Option<u64>,
    /// Expected rootfs tarball size, used to validate cached downloads.
    pub rootfs_size: Option<u64>,
}

/// Map the host CPU architecture to the name used by the image server.
pub fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Directory under which image tarballs are cached.
pub fn cache_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(path).join("coastnet").join("images");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".cache")
            .join("coastnet")
            .join("images");
    }
    std::env::temp_dir().join("coastnet").join("images")
}

/// Resolve a community reference against the simplestreams index.
pub fn resolve(reference: &str, server: &str) -> Result<ResolvedImage> {
    let spec = reference
        .strip_prefix(COMMUNITY_SCHEME)
        .unwrap_or(reference);
    let key = product_key(spec)?;

    let index_url = format!("{server}/streams/v1/images.json");
    let body = http_get_string(&index_url)?;
    let index: Index = serde_json::from_str(&body)
        .with_context(|| format!("failed to parse simplestreams index from {index_url}"))?;

    let product = index
        .products
        .get(&key)
        .or_else(|| {
            index
                .products
                .values()
                .find(|product| product.matches_alias(spec))
        })
        .with_context(|| {
            format!(
                "no image matching `{spec}` on {server}\n\
                 try a reference such as `community:gentoo/current/amd64/systemd`"
            )
        })?;

    let version = product
        .versions
        .keys()
        .max()
        .with_context(|| format!("image `{key}` has no published versions"))?
        .clone();
    let items = &product.versions[&version].items;

    let metadata = items
        .get("incus.tar.xz")
        .or_else(|| items.get("lxd.tar.xz"))
        .with_context(|| format!("image `{key}` version `{version}` has no metadata tarball"))?;
    let rootfs = items
        .get("root.tar.xz")
        .with_context(|| format!("image `{key}` version `{version}` has no rootfs tarball"))?;

    Ok(ResolvedImage {
        alias: alias_for(&key),
        metadata_url: join_url(server, &metadata.path),
        rootfs_url: join_url(server, &rootfs.path),
        version,
        metadata_size: metadata.size,
        rootfs_size: rootfs.size,
    })
}

/// Download `url` into `dest`, reusing an already-complete cached file.
pub fn download(url: &str, dest: &Path, expected_size: Option<u64>) -> Result<()> {
    if dest.exists() {
        let size_matches = match expected_size {
            Some(expected) => fs::metadata(dest).map(|meta| meta.len()).ok() == Some(expected),
            None => true,
        };
        if size_matches {
            return Ok(());
        }
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    let response = ureq::get(url)
        .call()
        .with_context(|| format!("failed to download {url}"))?;
    let mut reader = response.into_reader();

    let partial = dest.with_extension("part");
    let mut file = fs::File::create(&partial)
        .with_context(|| format!("failed to create {}", partial.display()))?;
    std::io::copy(&mut reader, &mut file)
        .with_context(|| format!("failed while downloading {url}"))?;
    fs::rename(&partial, dest).with_context(|| format!("failed to finalize {}", dest.display()))?;

    Ok(())
}

fn http_get_string(url: &str) -> Result<String> {
    let response = ureq::get(url)
        .call()
        .with_context(|| format!("failed to fetch {url}"))?;
    let mut body = String::new();
    response
        .into_reader()
        .read_to_string(&mut body)
        .with_context(|| format!("failed to read response from {url}"))?;
    Ok(body)
}

/// Turn `gentoo/current/amd64/systemd` into the simplestreams product key
/// `gentoo:current:amd64:systemd`, defaulting the architecture when omitted.
fn product_key(spec: &str) -> Result<String> {
    let parts: Vec<&str> = spec.split('/').filter(|part| !part.is_empty()).collect();
    let key = match parts.as_slice() {
        [os, release, arch, variant] => format!("{os}:{release}:{arch}:{variant}"),
        [os, release, variant] => format!("{os}:{release}:{}:{variant}", host_arch()),
        [os, release] => format!("{os}:{release}:{}:default", host_arch()),
        _ => bail!(
            "invalid community image reference `{spec}`\n\
             expected `os/release/arch/variant` or `os/release/variant`"
        ),
    };
    Ok(key)
}

fn alias_for(key: &str) -> String {
    format!("coastnet-{}", key.replace(':', "-"))
}

fn join_url(server: &str, path: &str) -> String {
    format!(
        "{}/{}",
        server.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[derive(Debug, Deserialize)]
struct Index {
    #[serde(default)]
    products: HashMap<String, Product>,
}

#[derive(Debug, Deserialize)]
struct Product {
    #[serde(default)]
    aliases: String,
    #[serde(default)]
    versions: HashMap<String, Version>,
}

impl Product {
    fn matches_alias(&self, alias: &str) -> bool {
        self.aliases
            .split(',')
            .any(|candidate| candidate.trim() == alias)
    }
}

#[derive(Debug, Deserialize)]
struct Version {
    #[serde(default)]
    items: HashMap<String, Item>,
}

#[derive(Debug, Deserialize)]
struct Item {
    path: String,
    #[serde(default)]
    size: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_community_scheme() {
        assert!(is_community("community:gentoo/current/amd64/systemd"));
        assert!(!is_community("images:gentoo/current/amd64/systemd"));
        assert!(!is_community("local:coastnet-base"));
    }

    #[test]
    fn builds_product_keys() {
        assert_eq!(
            product_key("gentoo/current/amd64/systemd").unwrap(),
            "gentoo:current:amd64:systemd"
        );
        assert_eq!(
            product_key("gentoo/current/systemd").unwrap(),
            format!("gentoo:current:{}:systemd", host_arch())
        );
    }

    #[test]
    fn rejects_short_references() {
        assert!(product_key("gentoo").is_err());
    }

    #[test]
    fn aliases_are_lxd_safe() {
        assert_eq!(
            alias_for("gentoo:current:amd64:systemd"),
            "coastnet-gentoo-current-amd64-systemd"
        );
    }

    #[test]
    fn joins_urls() {
        assert_eq!(
            join_url("https://example.org/", "/images/root.tar.xz"),
            "https://example.org/images/root.tar.xz"
        );
    }
}
