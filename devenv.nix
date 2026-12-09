{ pkgs, ... }:
{
  # Inner development environment, evaluated by devenv inside the coastnet
  # container (mounted at /workspace). Reference: https://devenv.sh/packages/
  packages = [
    pkgs.docker
    pkgs.tailscale
  ];

  # Tailscale selects its tailnet from the auth key used with `tailscale up`.
  # This variable is for your own scripts and configuration.
  env.TAILSCALE_TAILNET = "your-tailnet.ts.net";

  # Docker and Tailscale daemons are not started by devenv. Start them
  # separately, or point Docker at a daemon running on the host.
}
