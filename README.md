# cliperr

cliperr keeps the clipboard in sync between your computers. Copy text, an
image or files on one machine and paste them on another. You can also send
files and folders from the command line.

It works on macOS and on Linux with Wayland. Everything goes over SSH, so
there are no accounts, no extra ports to open and no servers in between. If
you can `ssh` from one machine to the other, cliperr can connect them.

Each machine runs a small background process with a tray icon. The tray menu
shows who is connected and opens a settings window.

## How it works

The background process (`cliperr daemon`) runs `ssh <peer> cliperr bridge` for
every peer in its settings. The bridge on the other machine passes the data to
the daemon there. SSH takes care of logging in and encryption.

Because of this:

- you only need to add a peer on one of the two machines;
- the machine you connect to must have SSH login enabled and `cliperr` on the
  `PATH` of non-interactive SSH sessions (see [Troubleshooting](#troubleshooting));
- login has to work without a password prompt, so use an SSH key or an agent.

## Requirements

**macOS:** nothing extra. To let other machines connect to your Mac, turn on
Remote Login in System Settings > General > Sharing.

**Linux:**

- a Wayland session whose compositor supports the data-control protocol, which
  is what `wl-clipboard` uses (X11 is not supported);
- `wl-clipboard`, `notify-send` and `ssh`;
- an SSH server, if other machines should connect to this one;
- a system tray, if you want the icon (KDE, waybar, DankMaterialShell and
  others work; GNOME needs an extension for it).

The `.deb` and `.rpm` packages pull in `wl-clipboard`, `notify-send` and
`ssh` for you.

## Install

Packages for every release are on the
[releases page](https://github.com/gac3k/cliperr/releases). The commands below
always fetch the latest one.

### macOS

The installer works on both Apple Silicon and Intel Macs. It puts `cliperr`
in `/usr/local/bin` and starts it at every login, right after installing too.

```sh
curl -LO https://github.com/gac3k/cliperr/releases/latest/download/cliperr-macos.pkg
sudo installer -pkg cliperr-macos.pkg -target /
```

The package is not signed. If you download it with a browser and double-click
it, macOS refuses to open it. Go to System Settings > Privacy & Security and
click "Open Anyway", or use the commands above.

To uninstall:

```sh
launchctl bootout gui/$(id -u)/io.github.gac3k.cliperr
sudo rm /usr/local/bin/cliperr /Library/LaunchAgents/io.github.gac3k.cliperr.plist
sudo pkgutil --forget io.github.gac3k.cliperr
```

### Debian, Ubuntu

```sh
curl -LO https://github.com/gac3k/cliperr/releases/latest/download/cliperr-linux-$(dpkg --print-architecture).deb
sudo apt install ./cliperr-linux-*.deb
systemctl --user enable --now cliperr
```

### Fedora, openSUSE

```sh
sudo dnf install https://github.com/gac3k/cliperr/releases/latest/download/cliperr-linux-$(uname -m).rpm
systemctl --user enable --now cliperr
```

On openSUSE, download the file and use `sudo zypper install ./cliperr-linux-*.rpm`.

The last command starts cliperr now and at every login. It needs a session
that starts `graphical-session.target`; most desktops do. With a compositor
like Hyprland or Sway you can instead start `cliperr daemon` from its config
file (for example `exec-once = cliperr daemon` in Hyprland).

The Linux packages need glibc 2.35 or newer (Ubuntu 22.04, Debian 13,
Fedora 36 and later). They exist for x86_64 and aarch64.

### Other Linux distributions

Install `wl-clipboard`, `libnotify` and `openssh` with your package manager
first. Then:

```sh
curl -L https://github.com/gac3k/cliperr/releases/latest/download/cliperr-linux-$(uname -m).tar.gz | tar xz
sudo install -m 755 cliperr /usr/bin/
sudo install -Dm 644 packaging/linux/cliperr.service -t /usr/lib/systemd/user
sudo install -Dm 644 assets/cliperr.desktop -t /usr/share/applications
sudo install -Dm 644 assets/cliperr.svg -t /usr/share/icons/hicolor/scalable/apps
systemctl --user enable --now cliperr
```

### Nix

The flake has a package and a Home Manager module. The module installs
cliperr and starts the daemon at login (systemd on Linux, launchd on macOS).

```nix
# flake.nix
inputs.cliperr.url = "github:gac3k/cliperr";

# Home Manager configuration
imports = [ inputs.cliperr.homeManagerModules.default ];
services.cliperr.enable = true;
```

To try it without installing: `nix run github:gac3k/cliperr -- gui`.

### From source

You need a recent stable Rust.

```sh
cargo install --git https://github.com/gac3k/cliperr
```

Then start `cliperr daemon` at login yourself, for example with the service
file from `packaging/linux/` or the launchd agent from `packaging/macos/`
(change the path to the binary in it).

"Quit" in the tray menu stops cliperr until you log in again. If it crashes,
systemd or launchd restarts it.

## Set up

1. Make sure you can log in from one machine to the other without typing a
   password: `ssh my-other-pc` should just work.
2. Check that the other machine finds cliperr over SSH:
   `ssh my-other-pc 'command -v cliperr'` should print a path.
3. Open the settings from the tray icon (or run `cliperr gui`), click "Add
   peer", type the SSH destination and click "Save".

The destination is anything `ssh` accepts: an alias from `~/.ssh/config`,
`user@host`, or `ssh://user@host:2222`.

Copy something. It should show up on the other machine's clipboard.

### Finding peers on the local network

With "Find peers on the local network" turned on (the default), cliperr
announces itself with a UDP broadcast on port 47823 and connects to other
cliperr machines it hears. It only connects to machines whose SSH host key is
already in your `known_hosts`, so you still need to have connected to them
with `ssh` once. Turn it off in the settings if you don't want this.

## Command line

```
cliperr daemon                     run the sync daemon and its tray icon
cliperr gui                        open the settings window
cliperr status                     show the daemon's connections
cliperr send [--to PEER] PATH...   send files or directories to connected peers
cliperr bridge                     used by peers over SSH, you don't run it yourself
```

`cliperr send` sends to all connected peers unless you pick one with `--to`.
Received files go to `~/Downloads` unless you change it in the settings.

`cliperr status` exits with code 1 when no peer is connected, so you can use
it in scripts.

## Settings

The settings window writes `~/.config/cliperr/config.toml`. You can also edit
the file by hand; the daemon picks up changes right away. A file only needs
the values you want to change:

```toml
sync_images = false
max_size_mb = 50

[[peers]]
host = "my-other-pc"

[[peers]]
host = "me@macbook.local"
remote_command = "/usr/local/bin/cliperr"
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Turns syncing on or off. Also in the tray menu. |
| `name` | hostname | How this machine shows up on the others. |
| `sync_text`, `sync_images`, `sync_files` | `true` | What kind of clipboard content to sync. |
| `sync_concealed` | `false` | Also sync what password managers mark as secret. |
| `max_size_mb` | `100` | Bigger clipboard content is not synced. |
| `download_dir` | `~/Downloads` | Where files from `cliperr send` are saved. |
| `notifications` | `true` | Show a notification when files arrive. |
| `discovery` | `true` | Find peers on the local network. |
| `peers[].host` | | SSH destination. |
| `peers[].enabled` | `true` | Lets you turn off one peer without removing it. |
| `peers[].remote_command` | `cliperr` | How to start cliperr on that peer. |

## Troubleshooting

**The peer shows "command not found" or never connects.** SSH runs commands
without loading your full shell setup, so `PATH` is short. On a Mac it is
only `/usr/bin:/bin:/usr/sbin:/sbin`. Either add this line to `~/.zshenv` on
the Mac:

```sh
export PATH="/usr/local/bin:$PATH"
```

or set `remote_command` for that peer to the full path, as in the example
above. `ssh my-other-pc 'command -v cliperr'` tells you if it works.

**Nothing syncs on Linux.** Check that `wl-paste` works in your session. If
the daemon runs as a systemd service, it needs `WAYLAND_DISPLAY` from your
session; most compositors pass it on, otherwise start the daemon from the
compositor config.

**Where are the logs?** On Linux: `journalctl --user -u cliperr`. On macOS:
`/tmp/cliperr.err.log`.

## Releasing

Releases are made by [semantic-release](https://semantic-release.gitbook.io)
from the commit messages, so there is nothing to do by hand. Write commits in
the [Conventional Commits](https://www.conventionalcommits.org) format:

- `fix: ...` makes a patch release (1.2.3 to 1.2.4);
- `feat: ...` makes a minor release (1.2.3 to 1.3.0);
- `feat!: ...`, or `BREAKING CHANGE:` in the commit body, makes a major
  release (1.2.3 to 2.0.0);
- `docs:`, `ci:`, `chore:`, `refactor:` and others don't make a release.

On every push to `main` the [release workflow](.github/workflows/release.yml)
checks the commits since the last tag. If one of them calls for a release, it:

1. sets the new version in `Cargo.toml` and `Cargo.lock` and commits that as
   `chore(release): X.Y.Z` (the Nix package reads the version from there);
2. tags the commit `vX.Y.Z` and creates a GitHub release with notes built from
   the commits;
3. builds the `.deb`, `.rpm` and `.tar.gz` files for Linux x86_64 and aarch64
   and the macOS `.pkg`, and attaches them to the release.

The release shows up a few minutes before its files do. Pull after a release,
since the workflow pushes the version commit to `main`.

## License

MIT
