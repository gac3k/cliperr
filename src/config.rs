//! `~/.config/cliperr/config.toml`: edited by the settings window, the tray
//! toggle or by hand; the daemon reloads it whenever it changes.

use std::{env, fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Master switch; when off nothing is sent and incoming clips are ignored.
    pub enabled: bool,
    /// How this machine introduces itself to peers; empty means the hostname.
    pub name: String,
    pub sync_text: bool,
    pub sync_images: bool,
    pub sync_files: bool,
    /// Also send clips that password managers mark as concealed.
    pub sync_concealed: bool,
    /// Largest clip (text, image or copied files in total) sent automatically.
    pub max_size_mb: u64,
    /// Where files from `cliperr send` land.
    pub download_dir: String,
    pub notifications: bool,
    /// Announce this daemon on the local network and connect to others
    /// heard there, as long as ssh already trusts their host key.
    pub discovery: bool,
    pub peers: Vec<Peer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer {
    /// Anything `ssh` accepts as a destination: an alias from
    /// `~/.ssh/config`, `user@host` or `ssh://user@host:port`.
    pub host: String,
    pub enabled: bool,
    /// How to start cliperr on the peer, for when it is not on the PATH of
    /// non-interactive SSH sessions there.
    pub remote_command: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            sync_text: true,
            sync_images: true,
            sync_files: true,
            sync_concealed: false,
            max_size_mb: 100,
            download_dir: "~/Downloads".into(),
            notifications: true,
            discovery: true,
            peers: Vec::new(),
        }
    }
}

impl Default for Peer {
    fn default() -> Self {
        Self {
            host: String::new(),
            enabled: true,
            remote_command: "cliperr".into(),
        }
    }
}

impl Config {
    /// A missing file is the default configuration.
    pub fn load() -> Result<Self, String> {
        match fs::read_to_string(path()) {
            Ok(text) => toml::from_str(&text).map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = path();
        fs::create_dir_all(path.parent().unwrap())?;
        // Written next to the target and renamed so the daemon never reads a
        // half-written file.
        let tmp = path.with_extension("toml.tmp");
        fs::write(
            &tmp,
            toml::to_string_pretty(self).map_err(io::Error::other)?,
        )?;
        fs::rename(tmp, path)
    }

    pub fn name(&self) -> String {
        if self.name.trim().is_empty() {
            hostname()
        } else {
            self.name.trim().to_owned()
        }
    }

    pub fn download_dir(&self) -> PathBuf {
        match self.download_dir.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(&self.download_dir),
        }
    }
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `len` bytes into the buffer.
    unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    let name = String::from_utf8_lossy(&buf);
    name.trim_end_matches('\0')
        .split('.')
        .next()
        .unwrap_or_default()
        .to_owned()
}

pub fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(fallback))
        .join("cliperr")
}

pub fn path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("config.toml")
}

pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache")
}

/// Deliberately independent of the environment: the daemon (started by
/// systemd or launchd) and `cliperr bridge` (started by sshd) must agree.
pub fn socket_path() -> PathBuf {
    home().join(".local/state/cliperr/cliperr.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let mut cfg = Config::default();
        cfg.peers.push(Peer {
            host: "dom@dom-pc".into(),
            ..Peer::default()
        });
        cfg.peers.push(Peer {
            host: "ssh://dom@10.0.0.2:2222".into(),
            enabled: false,
            remote_command: "~/.local/bin/cliperr".into(),
        });
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), cfg);

        // Hand-written files only say what differs from the defaults.
        let cfg: Config =
            toml::from_str("sync_images = false\n[[peers]]\nhost = \"pc\"\n").unwrap();
        assert!(cfg.enabled && cfg.sync_text && !cfg.sync_images);
        assert_eq!(cfg.peers[0].remote_command, "cliperr");
        assert!(toml::from_str::<Config>("enabled = maybe").is_err());
    }
}
