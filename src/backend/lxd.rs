// SPDX-License-Identifier: AGPL-3.0-or-later

//! LXD backend implemented through the `lxc` CLI.
//!
//! The CLI is intentionally used instead of the REST API for v0.1: it is stable,
//! works with the local Unix socket, and keeps the daemon as a separate process
//! (which also keeps LXD's AGPL-3.0-only code outside this work).

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::backend::{
    Backend, InstanceInfo, LaunchSpec, device_name, run_allow_failure, run_capture, run_streaming,
    shell_join,
};

const DEFAULT_PROFILE: &str = "coastnet-nesting";

pub struct Lxd {
    binary: String,
    profile: String,
}

impl Lxd {
    pub fn new() -> Self {
        Self {
            binary: std::env::var("COASTNET_LXC").unwrap_or_else(|_| "lxc".to_string()),
            profile: DEFAULT_PROFILE.to_string(),
        }
    }

    fn run(&self, args: &[&str]) -> Result<std::process::Output> {
        run_capture(&self.binary, &to_args(args))
    }

    fn raw_list(&self, name: Option<&str>) -> Result<Vec<RawInstance>> {
        let mut args = to_args(&["list", "--format", "json"]);
        if let Some(name) = name {
            args.push(name.to_string());
        }

        let output = run_capture(&self.binary, &args)?;
        let text = String::from_utf8(output.stdout)
            .context("`lxc list --format json` returned non-UTF-8 output")?;
        let instances: Vec<RawInstance> = serde_json::from_str(&text)
            .context("failed to parse `lxc list --format json` output")?;
        Ok(instances)
    }

    /// Turn a manifest image reference into something `lxc launch` accepts.
    ///
    /// Plain references (`images:...`, `local:...`, a fingerprint) pass through.
    /// Community references are downloaded from the free image server and
    /// imported into the local LXD image store first.
    fn ensure_image(&self, reference: &str) -> Result<String> {
        if !crate::image::is_community(reference) {
            return Ok(reference.to_string());
        }

        let resolved = crate::image::resolve(reference, crate::image::COMMUNITY_SERVER)?;
        let local = format!("local:{}", resolved.alias);

        if self.image_exists(&resolved.alias)? {
            return Ok(local);
        }

        let directory = crate::image::cache_dir().join(&resolved.alias);
        let metadata = directory.join("incus.tar.xz");
        let rootfs = directory.join("rootfs.tar.xz");

        println!(
            "coastnet: downloading {reference} (version {})",
            resolved.version
        );
        crate::image::download(&resolved.metadata_url, &metadata, resolved.metadata_size)?;
        crate::image::download(&resolved.rootfs_url, &rootfs, resolved.rootfs_size)?;

        println!("coastnet: importing image as {}", resolved.alias);
        let metadata = metadata.to_string_lossy().into_owned();
        let rootfs = rootfs.to_string_lossy().into_owned();
        self.run(&[
            "image",
            "import",
            &metadata,
            &rootfs,
            "--alias",
            &resolved.alias,
        ])?;

        Ok(local)
    }

    fn image_exists(&self, alias: &str) -> Result<bool> {
        let reference = format!("local:{alias}");
        let output = run_allow_failure(&self.binary, &to_args(&["image", "info", &reference]))?;
        Ok(output.status.success())
    }
}

impl Default for Lxd {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for Lxd {
    fn check(&self) -> Result<()> {
        if !crate::backend::binary_exists(&self.binary) {
            bail!(
                "`{}` was not found on PATH.\n\
                 Install LXD and enable the daemon:\n\
                 \n  {}\n  sudo systemctl enable --now lxd.socket\n  sudo lxd init --auto\n  sudo usermod -aG lxd \"$USER\"\n  newgrp lxd\n",
                self.binary,
                crate::host::install_hint()
            );
        }

        let output = run_allow_failure(&self.binary, &to_args(&["info"]))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "cannot talk to the LXD daemon.\n\
                 Make sure `lxd.socket` (or `lxd.service`) is running and that your user is in the `lxd` group.\n{}",
                stderr.trim()
            );
        }

        Ok(())
    }

    fn ensure_nesting_profile(&self) -> Result<()> {
        let shown = run_allow_failure(&self.binary, &to_args(&["profile", "show", &self.profile]))?;
        if !shown.status.success() {
            self.run(&["profile", "create", &self.profile])?;
        }

        for (key, value) in [
            ("security.nesting", "true"),
            ("security.syscalls.intercept.mknod", "true"),
            ("security.syscalls.intercept.setxattr", "true"),
        ] {
            self.run(&["profile", "set", &self.profile, key, value])?;
        }

        Ok(())
    }

    fn show_nesting_profile(&self) -> Result<String> {
        let output = self.run(&["profile", "show", &self.profile])?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn remove_nesting_profile(&self) -> Result<()> {
        self.run(&["profile", "delete", &self.profile])?;
        Ok(())
    }

    fn exists(&self, name: &str) -> Result<bool> {
        let output = run_allow_failure(&self.binary, &to_args(&["info", name]))?;
        Ok(output.status.success())
    }

    fn create(&self, spec: &LaunchSpec) -> Result<()> {
        if spec.nesting {
            self.ensure_nesting_profile()?;
        }

        let image = self.ensure_image(&spec.image)?;
        let mut args = to_args(&["launch", &image, &spec.name]);

        if spec.nesting {
            args.extend(to_args(&[
                "--profile",
                "default",
                "--profile",
                &self.profile,
            ]));
        }

        args.extend(to_args(&["-c", "user.coastnet.managed=true"]));
        args.extend(to_args(&[
            "-c",
            &format!("user.coastnet.project={}", spec.project),
        ]));
        args.extend(to_args(&["-c", "user.coastnet.version=1"]));

        if let Some(cpu) = spec.cpu {
            args.extend(to_args(&["-c", &format!("limits.cpu={cpu}")]));
        }
        if let Some(memory) = &spec.memory {
            args.extend(to_args(&["-c", &format!("limits.memory={memory}")]));
        }

        if let Err(error) = run_capture(&self.binary, &args) {
            let _ = run_allow_failure(&self.binary, &to_args(&["delete", &spec.name, "--force"]));
            return Err(error.context(format!("failed to create LXD instance `{}`", spec.name)));
        }

        let mut used = HashSet::new();
        for (index, mount) in spec.mounts.iter().enumerate() {
            let mut device = device_name(&mount.path, index);
            if !used.insert(device.clone()) {
                device = format!("{device}-{index}");
                used.insert(device.clone());
            }

            let mut args = to_args(&["config", "device", "add", &spec.name, &device, "disk"]);
            args.push(format!("source={}", mount.source.display()));
            args.push(format!("path={}", mount.path));
            if mount.shift {
                args.push("shift=true".to_string());
            }
            if mount.readonly {
                args.push("readonly=true".to_string());
            }

            if let Err(error) = run_capture(&self.binary, &args) {
                let _ =
                    run_allow_failure(&self.binary, &to_args(&["delete", &spec.name, "--force"]));
                return Err(error.context(format!(
                    "failed to mount {} at {} in `{}`",
                    mount.source.display(),
                    mount.path,
                    spec.name
                )));
            }
        }

        Ok(())
    }

    fn start(&self, name: &str) -> Result<()> {
        self.run(&["start", name])?;
        Ok(())
    }

    fn stop(&self, name: &str) -> Result<()> {
        self.run(&["stop", name])?;
        Ok(())
    }

    fn destroy(&self, name: &str) -> Result<()> {
        self.run(&["delete", name, "--force"])?;
        Ok(())
    }

    fn shell(&self, name: &str, user: Option<&str>) -> Result<i32> {
        let mut args = to_args(&["exec", name, "--"]);
        match user {
            Some(user) => args.extend(to_args(&["su", "-l", user])),
            None => args.extend(to_args(&["/bin/bash", "-l"])),
        }
        run_streaming(&self.binary, &args)
    }

    fn exec(
        &self,
        name: &str,
        argv: &[String],
        user: Option<&str>,
        _interactive: bool,
    ) -> Result<i32> {
        let mut args = to_args(&["exec", name, "--"]);
        match user {
            Some(user) => {
                args.extend(to_args(&["su", "-l", user, "-c"]));
                args.push(shell_join(argv));
            }
            None => args.extend(argv.iter().cloned()),
        }
        run_streaming(&self.binary, &args)
    }

    fn list(&self) -> Result<Vec<InstanceInfo>> {
        let mut instances: Vec<InstanceInfo> = self
            .raw_list(None)?
            .into_iter()
            .filter(|raw| {
                let config = raw.effective_config();
                let managed = config
                    .get("user.coastnet.managed")
                    .map(|value| value == "true")
                    .unwrap_or(false);
                managed || raw.name.starts_with("coastnet-")
            })
            .map(RawInstance::into_info)
            .collect();

        instances.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(instances)
    }

    fn status(&self, name: &str) -> Result<Option<InstanceInfo>> {
        Ok(self
            .raw_list(Some(name))?
            .into_iter()
            .find(|raw| raw.name == name)
            .map(RawInstance::into_info))
    }

    fn logs(&self, name: &str) -> Result<String> {
        let output = self.run(&["info", name, "--show-log"])?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn to_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

#[derive(Debug, Deserialize)]
struct RawInstance {
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    config: HashMap<String, String>,
    #[serde(default)]
    expanded_config: HashMap<String, String>,
    #[serde(default)]
    state: Option<RawState>,
}

impl RawInstance {
    fn effective_config(&self) -> &HashMap<String, String> {
        if self.expanded_config.is_empty() {
            &self.config
        } else {
            &self.expanded_config
        }
    }

    fn into_info(self) -> InstanceInfo {
        let (image, project) = {
            let config = self.effective_config();
            (
                config.get("image.description").cloned(),
                config.get("user.coastnet.project").cloned(),
            )
        };

        let mut ipv4 = Vec::new();
        if let Some(state) = self.state {
            if let Some(networks) = state.network {
                for interface in networks.into_values() {
                    for address in interface.addresses {
                        if address.family == "inet" && address.scope == "global" {
                            ipv4.push(address.address);
                        }
                    }
                }
            }
        }
        ipv4.sort();

        InstanceInfo {
            name: self.name,
            status: self.status,
            image,
            project,
            ipv4,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawState {
    #[serde(default)]
    network: Option<HashMap<String, RawInterface>>,
}

#[derive(Debug, Deserialize)]
struct RawInterface {
    #[serde(default)]
    addresses: Vec<RawAddress>,
}

#[derive(Debug, Deserialize)]
struct RawAddress {
    #[serde(default)]
    family: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    scope: String,
}
