# coastnet

AGPL-3.0-or-later development environments on **LXD** (system containers, backed
by LXC).

`coastnet` is a small Rust CLI that turns a TOML manifest into a disposable
Gentoo systemd dev container. It keeps the container runtime external (LXD) and
uses a backend trait so other runtimes can be added later.

## What it does

- Pulls a stock **Gentoo systemd** image from the free community image server
  (`images.linuxcontainers.org`) and imports it into LXD on first use.
- Creates an unprivileged LXD instance named after your project.
- Mounts your project directory at `/workspace` (idmapped `shift=true` mount).
- Creates a dev user and runs your provisioning steps as root.
- Gives you `shell`, `exec`, `start`, `stop`, `status`, `list`, `logs`, and
  `destroy`.
- Optionally enables nested Docker/Podman through an opt-in LXD profile.

LXD is **AGPL-3.0-only** and runs as a separate daemon; this project talks to it
through the `lxc` CLI. This project itself is licensed
**AGPL-3.0-or-later** (see `LICENSE`).

## Requirements

- Linux with LXD 6.x (Arch/CachyOS package: `lxd`)
- An unprivileged user in the `lxd` group
- A subordinate ID range for `root` (`/etc/subuid`, `/etc/subgid`); `coastnet setup`
  (or `coastnet up`) adds it with a single `sudo` prompt
- The `lxc` client on `PATH`
- Rust 1.85+ to build

### Install LXD

`coastnet` does not install packages itself; it only needs `lxc` on `PATH` and a
reachable LXD daemon. `coastnet doctor` detects your distro from
`/etc/os-release` and prints the matching command:

| Distro | Command |
| --- | --- |
| Arch / CachyOS | `sudo pacman -S --needed lxd` |
| Debian | `sudo apt install lxd` |
| Ubuntu | `sudo snap install lxd` |
| Fedora / RHEL | `sudo dnf install lxd` |
| openSUSE | `sudo zypper install lxd` |
| Gentoo | `sudo emerge --ask app-containers/lxd` |
| Alpine | `sudo apk add lxd` |
| NixOS | `virtualisation.lxd.enable = true;` |

Then initialize and join the group (systemd hosts):

```bash
sudo systemctl enable --now lxd.socket
sudo lxd init --auto
sudo usermod -aG lxd "$USER"
newgrp lxd
```

`lxd init --auto` creates the default storage pool and the `lxdbr0` network.
Verify with `lxc info`. `coastnet doctor` checks all of the above.

LXD runs as root, and LXC hands ID mapping to the setuid `newuidmap` helper
whenever it is installed, so an unprivileged container needs a `root` range in
`/etc/subuid` and `/etc/subgid`. `coastnet setup` (and `coastnet up`) add a
65,536-ID range for `root` with a single `sudo` prompt; you never edit those
files by hand. Remove exactly that range again with:

```bash
coastnet teardown
```

`teardown` only undoes host-level changes; containers and imported images are
left in place (use `coastnet destroy` for containers).

> Anyone in the `lxd` group is effectively root on the host. Treat membership
> accordingly.

#### Why not mkosi or Nix?

- **mkosi** builds OS images; it does not abstract host prerequisites. Its
  supported build targets are Fedora/Debian/Ubuntu/Arch/openSUSE/RHEL-family —
  there is no Gentoo target, so it cannot build the Gentoo guest or install LXD
  on a Gentoo/Arch host.
- **Nix** can supply the `lxc`/`lxd` binaries (`nix profile install nixpkgs#lxd`,
  currently 5.21.x), but on a non-NixOS host it does not set up the daemon unit,
  the `lxd` group, AppArmor profiles, or subuid/subgid mapping. That integration
  still has to be done by hand, so the distro hint above is the honest path.


## Build

```bash
cargo build --release
install -Dm755 target/release/coastnet ~/.local/bin/coastnet
```

Check the host:

```bash
coastnet doctor
```

## Quickstart

```bash
cd ~/Projects/my-project
coastnet init
$EDITOR coastnet.toml
coastnet up
coastnet shell
```

Inside the container you are the `dev` user at `/workspace`.

`coastnet up` performs the one-time host setup on first run. To run it
explicitly, or to undo it:

```bash
coastnet setup     # add root's /etc/subuid + /etc/subgid range
coastnet teardown  # remove exactly that range again
```

Run one-off commands from the host:

```bash
coastnet exec -- uname -a
coastnet exec --user root -- emerge --info
coastnet status
coastnet list
coastnet stop
coastnet destroy
```

`up` only provisions when it creates the container. To re-run provisioning on an
existing container:

```bash
coastnet up --provision
```

To recreate from scratch:

```bash
coastnet up --rebuild
```

## Manifest

`coastnet init` writes a commented `coastnet.toml`. Root keys must appear before
any table (`[limits]`, `[user]`, `[[mounts]]`) because of TOML scoping.

```toml
backend = "lxd"
name = "coastnet-my-project"
# image = "community:gentoo/current/amd64/systemd"
nesting = false
mount_project = true

provision = [
  "emerge-webrsync",
  "emerge --quiet app-admin/sudo dev-vcs/git",
  "echo '%wheel ALL=(ALL:ALL) ALL' > /etc/sudoers.d/wheel",
  "chmod 440 /etc/sudoers.d/wheel",
]

[limits]
cpu = 4
memory = "8GiB"

[user]
name = "dev"
shell = "/bin/bash"
groups = ["wheel", "users"]

[[mounts]]
source = "../shared"
path = "/shared"
shift = true
readonly = false
```

Notes:

- `name` defaults to `coastnet-<directory>`.
- `image` defaults to the Gentoo systemd image for the host architecture, using
  the `community:` scheme (see below).
- When `mounts` is omitted, the project directory is mounted at `/workspace`.
  Set `mount_project = false` to disable that default.
- `provision` commands run as root, in order, only after a new container is
  created (or with `up --provision`).
- Relative mount sources are resolved against the manifest directory.

### Images

`community:<os>/<release>/<arch>/<variant>` (or `community:<os>/<release>/<variant>`)
resolves against the free community image server. That server publishes
**Incus-format** tarballs, which LXD cannot launch directly, so `coastnet`
downloads `incus.tar.xz` + `root.tar.xz`, imports them with
`lxc image import`, and launches from the resulting local alias. Downloads are
cached under `$XDG_CACHE_HOME/coastnet/images` (or `~/.cache/coastnet/images`).
The import happens once per image version; later runs reuse the local alias.

Any other value is passed straight to `lxc launch`, so `local:<alias>`,
`images:...`, or a fingerprint still work.

## Nested Docker / Podman / devbox

Nesting is opt-in:

```toml
nesting = true
```

`coastnet up` then uses the `coastnet-nesting` LXD profile, which sets:

```text
security.nesting = true
security.syscalls.intercept.mknod = true
security.syscalls.intercept.setxattr = true
```

You can manage the profile directly:

```bash
coastnet profile install
coastnet profile show
coastnet profile remove
```

Inside the container, Docker/Podman work normally. If Docker's `overlay2` driver
fails on the container's storage, switch it to `fuse-overlayfs` or `vfs`.
`devbox` (Nix-based) works too; if Nix's sandbox is blocked by nested user
namespaces, set `sandbox = false` in `/etc/nix/nix.conf`.

Nested container engines are fine for single-user development, but they are not
a hostile multi-tenant security boundary.

## Containerfile?

LXD does **not** consume a Containerfile/Dockerfile. Its native image format is
`metadata.yaml` + `rootfs/`, packaged as a tar. LXC uses rootfs images/templates.
So the root `Containerfile` is not used by `coastnet` today.

If you later want the Containerfile to be authoritative, the conversion path is:

```bash
podman build -t coastnet-base .
# export the rootfs, then pack it with distrobuilder
distrobuilder pack-lxd <rootfs> <output>
lxc image import <output> --alias coastnet-base
```

That requires `buildah`, `skopeo`, `umoci`, and `distrobuilder` (all in Arch's
`extra`). Also note the current `FROM gentoo` is not a valid image reference;
the official Docker Hub image is `gentoo/stage3:systemd`.

## Architecture

```text
src/
  main.rs          entry point and exit codes
  cli.rs           clap commands
  config.rs        coastnet.toml parsing, name/path resolution
  host.rs          /etc/os-release detection + install hints
  image.rs         community image resolution + download
  provision.rs     user creation and provisioning steps
  backend/
    mod.rs         Backend trait + process helpers
    lxd.rs         LXD implementation via the lxc CLI
```

The `Backend` trait is the extension point. Adding a runtime means implementing
that trait and wiring a new name in `backend_for_name`; the CLI and provisioning
layer stay unchanged.

## License

AGPL-3.0-or-later. Every source file carries an
`SPDX-License-Identifier: AGPL-3.0-or-later` header. The full text is in
`LICENSE`.
