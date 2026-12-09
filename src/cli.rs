// SPDX-License-Identifier: AGPL-3.0-or-later

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::backend::{Backend, InstanceInfo, LaunchSpec, lxd::Lxd};
use crate::config::{self, Config};

#[derive(Debug, Parser)]
#[command(
    name = "coastnet",
    version,
    about = "AGPL-3.0-or-later development environments on LXD"
)]
pub struct Cli {
    /// Path to the project manifest.
    #[arg(
        long,
        global = true,
        default_value = "coastnet.toml",
        value_name = "FILE"
    )]
    pub config: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Write a starter coastnet.toml.
    Init {
        /// Overwrite an existing manifest.
        #[arg(long)]
        force: bool,
    },

    /// Create, start, and provision the development container.
    Up {
        /// Override the instance name from the manifest.
        #[arg(long)]
        name: Option<String>,
        /// Enable nested Docker/Podman for a newly created container.
        #[arg(long)]
        nesting: bool,
        /// Destroy and recreate an existing container.
        #[arg(long)]
        rebuild: bool,
        /// Re-run provisioning on an existing container.
        #[arg(long)]
        provision: bool,
        /// Create the container but skip provisioning.
        #[arg(long, conflicts_with = "provision")]
        no_provision: bool,
    },

    /// Open an interactive login shell.
    Shell {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        user: Option<String>,
    },

    /// Run a command inside the container.
    Exec {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        user: Option<String>,
        #[arg(
            required = true,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "COMMAND"
        )]
        command: Vec<String>,
    },

    /// Start a stopped container.
    Start {
        #[arg(long)]
        name: Option<String>,
    },

    /// Stop a running container.
    Stop {
        #[arg(long)]
        name: Option<String>,
    },

    /// Show the container's status.
    Status {
        #[arg(long)]
        name: Option<String>,
    },

    /// List containers managed by coastnet.
    List,

    /// Print the container's boot log.
    Logs {
        #[arg(long)]
        name: Option<String>,
    },

    /// Delete the container.
    Destroy {
        #[arg(long)]
        name: Option<String>,
        /// Skip the confirmation prompt.
        #[arg(long)]
        force: bool,
    },

    /// Check host prerequisites.
    Doctor,

    /// Manage the optional nesting profile.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// Create or update the nesting profile.
    Install,
    /// Show the nesting profile.
    Show,
    /// Delete the nesting profile.
    Remove,
}

pub fn run() -> Result<i32> {
    let cli = Cli::parse();

    match cli.command {
        Command::Init { force } => cmd_init(&cli.config, force),
        Command::Up {
            name,
            nesting,
            rebuild,
            provision,
            no_provision,
        } => cmd_up(&cli.config, name, nesting, rebuild, provision, no_provision),
        Command::Shell { name, user } => cmd_shell(&cli.config, name, user),
        Command::Exec {
            name,
            user,
            command,
        } => cmd_exec(&cli.config, name, user, command),
        Command::Start { name } => cmd_start(&cli.config, name),
        Command::Stop { name } => cmd_stop(&cli.config, name),
        Command::Status { name } => cmd_status(&cli.config, name),
        Command::List => cmd_list(&cli.config),
        Command::Logs { name } => cmd_logs(&cli.config, name),
        Command::Destroy { name, force } => cmd_destroy(&cli.config, name, force),
        Command::Doctor => cmd_doctor(),
        Command::Profile { command } => cmd_profile(command),
    }
}

fn cmd_init(path: &Path, force: bool) -> Result<i32> {
    if path.exists() && !force {
        bail!(
            "{} already exists (use --force to overwrite)",
            path.display()
        );
    }

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let directory = absolute
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("dev");
    let name = config::default_name_for_dir(directory);
    let contents = include_str!("../templates/coastnet.toml").replace("{{NAME}}", &name);

    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))?;

    println!("wrote {}", path.display());
    println!("next: edit the file, then run `coastnet up`");
    Ok(0)
}

fn cmd_up(
    config_path: &Path,
    name: Option<String>,
    nesting: bool,
    rebuild: bool,
    provision: bool,
    no_provision: bool,
) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;
    ensure_root_idmap()?;

    let name = resolved_name(&config, name);
    let nesting = nesting || config.manifest.nesting;

    if backend.exists(&name)? {
        if rebuild {
            println!("coastnet: destroying {name}");
            backend.destroy(&name)?;
        } else {
            match backend.status(&name)? {
                Some(info) if info.status == "Running" => {
                    println!("coastnet: {name} is already running")
                }
                Some(_) => {
                    backend.start(&name)?;
                    println!("coastnet: started {name}");
                }
                None => bail!("`{name}` exists but could not be inspected"),
            }

            if nesting && !config.manifest.nesting {
                eprintln!(
                    "coastnet: --nesting only applies when a container is created; use --rebuild to recreate it"
                );
            }

            if provision {
                crate::provision::apply(backend.as_ref(), &name, &config)?;
                println!("coastnet: provisioning complete");
            }

            print_shell_hint(&name);
            return Ok(0);
        }
    }

    let spec = LaunchSpec {
        name: name.clone(),
        image: config.image(),
        nesting,
        cpu: config.manifest.limits.cpu,
        memory: config.manifest.limits.memory.clone(),
        mounts: config.mounts()?,
        project: config.name.clone(),
    };

    backend.create(&spec)?;
    if no_provision {
        println!("coastnet: created {name} (provisioning skipped)");
    } else {
        crate::provision::apply(backend.as_ref(), &name, &config)?;
        println!("coastnet: created {name}");
    }
    print_shell_hint(&name);
    Ok(0)
}

fn cmd_shell(config_path: &Path, name: Option<String>, user: Option<String>) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    ensure_running(backend.as_ref(), &name)?;

    let user = user.or_else(|| config.manifest.user.as_ref().map(|user| user.name.clone()));

    backend.shell(&name, user.as_deref())
}

fn cmd_exec(
    config_path: &Path,
    name: Option<String>,
    user: Option<String>,
    command: Vec<String>,
) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    ensure_running(backend.as_ref(), &name)?;

    let user = user.or_else(|| config.manifest.user.as_ref().map(|user| user.name.clone()));

    backend.exec(&name, &command, user.as_deref(), false)
}

fn cmd_start(config_path: &Path, name: Option<String>) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    if !backend.exists(&name)? {
        bail!("container `{name}` does not exist; run `coastnet up` first");
    }

    if let Some(info) = backend.status(&name)? {
        if info.status == "Running" {
            println!("coastnet: {name} is already running");
            return Ok(0);
        }
    }

    ensure_root_idmap()?;
    backend.start(&name)?;
    println!("coastnet: started {name}");
    Ok(0)
}

fn cmd_stop(config_path: &Path, name: Option<String>) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    if !backend.exists(&name)? {
        bail!("container `{name}` does not exist; run `coastnet up` first");
    }

    if let Some(info) = backend.status(&name)? {
        if info.status != "Running" {
            println!("coastnet: {name} is already stopped");
            return Ok(0);
        }
    }

    backend.stop(&name)?;
    println!("coastnet: stopped {name}");
    Ok(0)
}

fn cmd_status(config_path: &Path, name: Option<String>) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    match backend.status(&name)? {
        Some(info) => {
            print_instance(&info);
            Ok(0)
        }
        None => bail!("container `{name}` does not exist"),
    }
}

fn cmd_list(config_path: &Path) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let instances = backend.list()?;
    if instances.is_empty() {
        println!("no coastnet containers");
        return Ok(0);
    }

    println!("{:<28} {:<10} {:<32} IPV4", "NAME", "STATE", "IMAGE");
    for info in instances {
        println!(
            "{:<28} {:<10} {:<32} {}",
            info.name,
            info.status,
            info.image.unwrap_or_else(|| "-".to_string()),
            info.ipv4.join(",")
        );
    }

    Ok(0)
}

fn cmd_logs(config_path: &Path, name: Option<String>) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    if !backend.exists(&name)? {
        bail!("container `{name}` does not exist; run `coastnet up` first");
    }

    let logs = backend.logs(&name)?;
    print!("{logs}");
    if !logs.ends_with('\n') {
        println!();
    }
    Ok(0)
}

fn cmd_destroy(config_path: &Path, name: Option<String>, force: bool) -> Result<i32> {
    let config = Config::load(config_path)?;
    let backend = backend_for(&config)?;
    backend.check()?;

    let name = resolved_name(&config, name);
    if !backend.exists(&name)? {
        println!("coastnet: {name} does not exist");
        return Ok(0);
    }

    if !force && !confirm(&format!("Destroy {name}? This cannot be undone."))? {
        println!("aborted");
        return Ok(0);
    }

    backend.destroy(&name)?;
    println!("coastnet: destroyed {name}");
    Ok(0)
}

fn cmd_doctor() -> Result<i32> {
    let binary = std::env::var("COASTNET_LXC").unwrap_or_else(|_| "lxc".to_string());
    let mut fatal = false;

    if crate::backend::binary_exists(&binary) {
        println!("[ok] `{binary}` is installed");

        match Lxd::new().check() {
            Ok(()) => println!("[ok] LXD daemon is reachable"),
            Err(error) => {
                println!("[!!] {error:#}");
                fatal = true;
            }
        }
    } else {
        println!("[!!] `{binary}` is missing");
        println!("     {}", crate::host::install_hint());
        if !crate::host::os_release()
            .map(|release| release.install_command().is_some())
            .unwrap_or(false)
            && crate::backend::binary_exists("nix")
        {
            println!("     or (non-NixOS): nix profile install nixpkgs#lxd");
            println!("     nix only provides the binaries; you must still run the daemon,");
            println!("     create the `lxd` group, and enable AppArmor/subuid mapping yourself.");
        }
        fatal = true;
    }

    match current_groups() {
        Some(groups) if groups.split_whitespace().any(|group| group == "lxd") => {
            println!("[ok] user is in the `lxd` group");
        }
        Some(_) => {
            println!("[!!] user is not in the `lxd` group");
            println!("     sudo usermod -aG lxd \"$USER\" && newgrp lxd");
        }
        None => println!("[??] could not determine the current groups"),
    }

    if has_root_idmap() {
        println!("[ok] root has a subuid/subgid range for unprivileged containers");
    } else {
        println!("[!!] root has no subuid/subgid range; unprivileged containers cannot start");
        println!("     run `coastnet up` to add it automatically, or:");
        println!(
            "     sudo usermod --add-subuids 1000000-1000999999 --add-subgids 1000000-1000999999 root"
        );
        fatal = true;
    }

    if fatal {
        bail!("host is not ready; fix the items above");
    }
    println!("host looks ready");
    Ok(0)
}

fn cmd_profile(command: ProfileCommand) -> Result<i32> {
    let backend = backend_for_name("lxd")?;
    backend.check()?;

    match command {
        ProfileCommand::Install => {
            backend.ensure_nesting_profile()?;
            println!("installed profile `coastnet-nesting`");
        }
        ProfileCommand::Show => {
            let profile = backend.show_nesting_profile()?;
            print!("{profile}");
            if !profile.ends_with('\n') {
                println!();
            }
        }
        ProfileCommand::Remove => {
            backend.remove_nesting_profile()?;
            println!("removed profile `coastnet-nesting`");
        }
    }

    Ok(0)
}

fn backend_for(config: &Config) -> Result<Box<dyn Backend>> {
    backend_for_name(&config.manifest.backend)
}

fn backend_for_name(name: &str) -> Result<Box<dyn Backend>> {
    match name {
        "lxd" => Ok(Box::new(Lxd::new())),
        other => bail!("unsupported backend `{other}` (available: lxd)"),
    }
}

fn resolved_name(config: &Config, override_name: Option<String>) -> String {
    override_name
        .map(|name| config::sanitize_name(&name))
        .unwrap_or_else(|| config.name.clone())
}

fn ensure_running(backend: &dyn Backend, name: &str) -> Result<()> {
    if !backend.exists(name)? {
        bail!("container `{name}` does not exist; run `coastnet up` first");
    }

    match backend.status(name)? {
        Some(info) if info.status != "Running" => {
            ensure_root_idmap()?;
            backend.start(name)?;
        }
        Some(_) => {}
        None => bail!("container `{name}` could not be inspected"),
    }

    Ok(())
}

fn print_instance(info: &InstanceInfo) {
    println!("name:    {}", info.name);
    println!("status:  {}", info.status);
    if let Some(image) = &info.image {
        println!("image:   {image}");
    }
    if let Some(project) = &info.project {
        println!("project: {project}");
    }
    if !info.ipv4.is_empty() {
        println!("ipv4:    {}", info.ipv4.join(", "));
    }
}

fn print_shell_hint(name: &str) {
    println!("  shell: coastnet shell --name {name}");
    println!("  exec:  coastnet exec --name {name} -- uname -a");
}

fn confirm(prompt: &str) -> Result<bool> {
    print!("{prompt} [y/N] ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn current_groups() -> Option<String> {
    let output = ProcessCommand::new("id").arg("-nG").output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Ensure the LXD daemon (running as root) has a subordinate ID range.
///
/// LXC refuses to map IDs directly while `newuidmap`/`newgidmap` are installed,
/// so an unprivileged container needs a `root` entry in `/etc/subuid` and
/// `/etc/subgid`. Rather than making the user edit those files, add the range
/// with a single interactive `sudo` prompt. The range matches LXD's default
/// 1e9-wide map.
fn ensure_root_idmap() -> Result<()> {
    if has_root_idmap() {
        return Ok(());
    }

    const RANGE: &str = "1000000-1000999999";
    let command = format!("sudo usermod --add-subuids {RANGE} --add-subgids {RANGE} root");

    if !io::stdin().is_terminal() {
        bail!(
            "root has no subuid/subgid range; unprivileged containers cannot start.\n\
             run this once, then retry:\n  {command}"
        );
    }

    eprintln!(
        "coastnet: root needs a subordinate ID range for unprivileged containers.\n\
         coastnet will add it now (one-time):\n  {command}"
    );

    let status = ProcessCommand::new("sudo")
        .args([
            "usermod",
            "--add-subuids",
            RANGE,
            "--add-subgids",
            RANGE,
            "root",
        ])
        .status()
        .context("failed to run `sudo usermod`")?;

    if !status.success() || !has_root_idmap() {
        bail!("could not add a subordinate ID range for root; run manually:\n  {command}");
    }

    println!("coastnet: added subuid/subgid range for root");
    Ok(())
}

/// LXD runs as root and needs a subordinate ID range for the root account to
/// start unprivileged containers.
fn has_root_idmap() -> bool {
    ["/etc/subuid", "/etc/subgid"]
        .iter()
        .all(|path| match fs::read_to_string(path) {
            Ok(contents) => contents
                .lines()
                .any(|line| line.trim_start().starts_with("root:")),
            Err(_) => false,
        })
}
