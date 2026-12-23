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

Install the packages:

```sh
# Debian, Ubuntu
sudo apt install wl-clipboard libnotify-bin openssh-client
# Fedora
sudo dnf install wl-clipboard libnotify openssh-clients
# Arch
sudo pacman -S wl-clipboard libnotify openssh
```

## Install

Prebuilt binaries are on the [releases page](https://github.com/gac3k/cliperr/releases).

### macOS

The download is one binary for both Apple Silicon and Intel Macs.

```sh
curl -L https://github.com/gac3k/cliperr/releases/latest/download/cliperr-macos-universal.tar.gz | tar xz
sudo mkdir -p /usr/local/bin
sudo install -m 755 cliperr /usr/local/bin/
```

The binary is not signed. Downloading with `curl` as above avoids the
Gatekeeper warning. If you downloaded it with a browser, run this once:

```sh
xattr -d com.apple.quarantine /usr/local/bin/cliperr
```

### Linux

There are builds for x86_64 and aarch64. They need glibc 2.35 or newer
(Ubuntu 22.04, Debian 13, Fedora 36 and later).

```sh
curl -L https://github.com/gac3k/cliperr/releases/latest/download/cliperr-linux-$(uname -m).tar.gz | tar xz
sudo install -m 755 cliperr /usr/local/bin/
# optional: an entry in your app launcher that opens the settings
install -Dm 644 assets/cliperr.desktop -t ~/.local/share/applications
install -Dm 644 assets/cliperr.svg -t ~/.local/share/icons/hicolor/scalable/apps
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

## Start it at login

Skip this if you use the Home Manager module.

### macOS

Save this as `~/Library/LaunchAgents/cliperr.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>cliperr</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/cliperr</string>
    <string>daemon</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardErrorPath</key>
  <string>/tmp/cliperr.err.log</string>
</dict>
</plist>
```

Then load it:

```sh
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/cliperr.plist
```

### Linux

Save this as `~/.config/systemd/user/cliperr.service`:

```ini
[Unit]
Description=cliperr clipboard and file sync
After=graphical-session.target
PartOf=graphical-session.target

[Service]
ExecStart=/usr/local/bin/cliperr daemon
Restart=on-failure
RestartSec=5

[Install]
WantedBy=graphical-session.target
```

Then enable it:

```sh
systemctl --user enable --now cliperr
```

This needs a session that starts `graphical-session.target`; most desktops do.
With a compositor like Hyprland or Sway you can instead start `cliperr daemon`
from its config file (for example `exec-once = cliperr daemon` in Hyprland).

"Quit" in the tray menu stops cliperr until you log in again. On either
system it is restarted automatically if it crashes.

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

1. Bump `version` in `Cargo.toml` and run `cargo build` so `Cargo.lock`
   follows. The Nix package reads the version from `Cargo.toml`.
2. Commit both files.
3. Tag and push:

   ```sh
   git tag v0.2.0
   git push origin main v0.2.0
   ```

The [release workflow](.github/workflows/release.yml) checks that the tag
matches `Cargo.toml`, builds Linux x86_64, Linux aarch64 and a universal macOS
binary, and publishes them with a `sha256sums.txt` file as a GitHub release.

## License

MIT
