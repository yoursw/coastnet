// SPDX-License-Identifier: AGPL-3.0-or-later

//! Provisioning steps executed inside the container.

use anyhow::{Result, bail};

use crate::backend::{Backend, shell_quote};
use crate::config::Config;

pub fn apply(backend: &dyn Backend, container: &str, config: &Config) -> Result<()> {
    if let Some(user) = &config.manifest.user {
        if user.name != "root" {
            let mut script = format!(
                "set -e\nid -u {user} >/dev/null 2>&1 || useradd -m -s {shell} {user}",
                user = shell_quote(&user.name),
                shell = shell_quote(&user.shell),
            );

            if !user.groups.is_empty() {
                let groups = user
                    .groups
                    .iter()
                    .map(|group| shell_quote(group))
                    .collect::<Vec<_>>()
                    .join(",");
                script.push_str(&format!(
                    "\nusermod -aG {groups} {user}",
                    user = shell_quote(&user.name)
                ));
            }

            run_step(backend, container, &script)?;
        }
    }

    for step in &config.manifest.provision {
        run_step(backend, container, step)?;
    }

    Ok(())
}

fn run_step(backend: &dyn Backend, container: &str, script: &str) -> Result<()> {
    println!("coastnet: provision: {script}");
    let argv = vec!["/bin/sh".to_string(), "-lc".to_string(), script.to_string()];
    let code = backend.exec(container, &argv, None, false)?;
    if code != 0 {
        bail!("provisioning step exited with status {code}: {script}");
    }
    Ok(())
}
