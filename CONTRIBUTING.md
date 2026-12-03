# Contributing to RamDog

Issues and pull requests are welcome in English or Portuguese. Use the bug or hardware report form; for grouping problems include the process name, executable and command line, with private information redacted. Discuss a new view or other large change in an issue first.

## Run locally

Install stable Rust and the native dependencies for your distribution:

```sh
# Arch / Omarchy
sudo pacman -S --needed base-devel rust pkgconf libxkbcommon wayland libx11 libxcursor libxi libxrandr mesa
# Debian / Ubuntu
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev libgl1-mesa-dev
```

Run `cargo run` from the checkout. To keep test settings separate:

```sh
XDG_CONFIG_HOME=/tmp/ramdog-dev/config XDG_STATE_HOME=/tmp/ramdog-dev/state cargo run
```

Run `scripts/check-contribution` before opening a PR. For a UI change, say which view, desktop and language you checked. For destructive actions, review what else the action affects and whether the confirmation makes that scope clear.

Leave version bumps to [release maintainers](docs/RELEASING.md). Contributions are licensed under the [MIT License](LICENSE).
