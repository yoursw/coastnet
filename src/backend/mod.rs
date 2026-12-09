// SPDX-License-Identifier: AGPL-3.0-or-later

//! Backend contract shared by LXD (and future) container runtimes.

pub mod lxd;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

/// A host path mounted into a container.
#[derive(Debug, Clone)]
pub struct ResolvedMount {
    pub source: PathBuf,
    pub path: String,
    pub shift: bool,
    pub readonly: bool,
}

/// Everything needed to create one managed instance.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub name: String,
    pub image: String,
    pub nesting: bool,
    pub cpu: Option<u32>,
    pub memory: Option<String>,
    pub mounts: Vec<ResolvedMount>,
    pub project: String,
}

/// A managed instance as reported by a backend.
#[derive(Debug, Clone)]
pub struct InstanceInfo {
    pub name: String,
    pub status: String,
    pub image: Option<String>,
    pub project: Option<String>,
    pub ipv4: Vec<String>,
}

/// Runtime abstraction. LXD is implemented today; nspawn/other runtimes can be
/// added without changing the CLI or provisioning layer.
pub trait Backend {
    fn check(&self) -> Result<()>;

    fn ensure_nesting_profile(&self) -> Result<()>;
    fn show_nesting_profile(&self) -> Result<String>;
    fn remove_nesting_profile(&self) -> Result<()>;

    fn exists(&self, name: &str) -> Result<bool>;
    fn create(&self, spec: &LaunchSpec) -> Result<()>;
    fn start(&self, name: &str) -> Result<()>;
    fn stop(&self, name: &str) -> Result<()>;
    fn destroy(&self, name: &str) -> Result<()>;

    fn shell(&self, name: &str, user: Option<&str>) -> Result<i32>;
    fn exec(
        &self,
        name: &str,
        argv: &[String],
        user: Option<&str>,
        interactive: bool,
    ) -> Result<i32>;

    fn list(&self) -> Result<Vec<InstanceInfo>>;
    fn status(&self, name: &str) -> Result<Option<InstanceInfo>>;
    fn logs(&self, name: &str) -> Result<String>;
}

/// Quote one argument for `sh -c` / `su -c`.
pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.:=@/".contains(&b))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Join arguments into one shell command line.
pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn render(program: &str, args: &[String]) -> String {
    std::iter::once(program.to_string())
        .chain(args.iter().cloned())
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn binary_exists(program: &str) -> bool {
    status_ok(program, &["--version".to_string()])
}

pub fn status_ok(program: &str, args: &[String]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Run a command, fail on a non-zero exit, and include stdout/stderr on error.
pub fn run_capture(program: &str, args: &[String]) -> Result<Output> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run `{}`", render(program, args)))?;

    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut detail = String::new();
        if !stdout.trim().is_empty() {
            detail.push_str("\nstdout:\n");
            detail.push_str(stdout.trim_end());
        }
        if !stderr.trim().is_empty() {
            detail.push_str("\nstderr:\n");
            detail.push_str(stderr.trim_end());
        }
        bail!(
            "command failed ({}): `{}`{}",
            output.status,
            render(program, args),
            detail
        );
    }

    Ok(output)
}

/// Run a command and return its output without treating non-zero as an error.
pub fn run_allow_failure(program: &str, args: &[String]) -> Result<Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run `{}`", render(program, args)))
}

/// Run a command with inherited stdio (interactive commands, provisioning).
pub fn run_streaming(program: &str, args: &[String]) -> Result<i32> {
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("failed to run `{}`", render(program, args)))?;
    Ok(status.code().unwrap_or(1))
}

/// Derive a stable, LXD-safe device name from a container path.
pub fn device_name(path: &str, index: usize) -> String {
    let trimmed = path.trim_matches('/');
    let base = if trimmed.is_empty() {
        "root".to_string()
    } else {
        trimmed.replace('/', "-")
    };

    let mut name: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();

    while name.contains("--") {
        name = name.replace("--", "-");
    }
    name = name.trim_matches('-').to_string();

    if name.is_empty() {
        name = format!("mnt-{index}");
    } else {
        name = format!("mnt-{name}");
    }

    if name.len() > 60 {
        name.truncate(60);
        name = name.trim_end_matches('-').to_string();
    }

    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_shell_arguments() {
        assert_eq!(shell_quote("plain"), "plain");
        assert_eq!(shell_quote("with space"), "'with space'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn joins_shell_arguments() {
        let args = vec!["echo".to_string(), "hi there".to_string()];
        assert_eq!(shell_join(&args), "echo 'hi there'");
    }

    #[test]
    fn makes_device_names() {
        assert_eq!(device_name("/workspace", 0), "mnt-workspace");
        assert_eq!(device_name("/mnt/data", 0), "mnt-mnt-data");
        assert_eq!(device_name("/", 0), "mnt-root");
        assert_eq!(device_name("/hello world", 0), "mnt-hello-world");
    }
}
