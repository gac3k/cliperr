//! cliperr: clipboard and file sync between computers over SSH.
//!
//! One daemon per machine. It dials every configured peer with
//! `ssh <host> cliperr bridge`; the bridge on the other end relays the
//! stream to that machine's daemon through a local socket, so SSH provides
//! all authentication and encryption and no extra port is opened.

mod clipboard;
mod config;
mod daemon;
mod gui;
mod proto;
mod tray;

use std::{
    env, fs,
    fs::File,
    io::{self, Read, Write},
    net::Shutdown,
    os::{fd::FromRawFd, unix::net::UnixStream},
    process::exit,
    thread,
};

use proto::Msg;

const USAGE: &str = "\
Usage: cliperr <command>

  daemon                      run the sync daemon and its tray icon
  gui                         open the settings window
  status                      show the daemon's connections
  send [--to PEER] PATH...    send files or directories to connected peers
  bridge                      relay stdin/stdout to the local daemon (run by peers over SSH)
";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["daemon"] => match daemon::Daemon::start() {
            Ok(daemon) => tray::run(daemon),
            Err(e) => Err(e),
        },
        ["gui"] => gui::run(),
        // Exits 1 with the same report when no peer is connected.
        ["status"] => daemon::control(&Msg::Status)
            .map(|text| print!("{text}"))
            .map_err(|text| {
                eprintln!("{}", text.trim_end());
                exit(1)
            }),
        ["send", "--to", peer, ref paths @ ..] if !paths.is_empty() => send(peer, paths),
        ["send", ref paths @ ..] if !paths.is_empty() && !paths[0].starts_with('-') => {
            send("", paths)
        }
        ["bridge"] => bridge(),
        // Run by `wl-paste --watch` with the new selection on stdin; all the
        // daemon wants is the line on stdout that says "changed".
        ["_tick"] => io::copy(&mut io::stdin(), &mut io::sink())
            .map(|_| println!())
            .map_err(|e| e.to_string()),
        _ => {
            eprint!("{USAGE}");
            exit(2)
        }
    };
    if let Err(e) = result {
        eprintln!("cliperr: {e}");
        exit(1);
    }
}

fn send(peer: &str, paths: &[&str]) -> Result<(), String> {
    let paths = paths
        .iter()
        // The daemon has its own working directory.
        .map(|p| match fs::canonicalize(p) {
            Ok(path) => path
                .into_os_string()
                .into_string()
                .map_err(|_| format!("{p}: not UTF-8")),
            Err(e) => Err(format!("{p}: {e}")),
        })
        .collect::<Result<_, _>>()?;
    let text = daemon::control(&Msg::Send {
        peer: peer.to_owned(),
        paths,
    })?;
    println!("{text}");
    Ok(())
}

fn bridge() -> Result<(), String> {
    let socket = UnixStream::connect(config::socket_path())
        .map_err(|e| format!("the daemon is not running on this machine ({e})"))?;
    // Raw descriptors: std's stdout holds bytes back until a newline.
    let (mut stdin, mut stdout) = unsafe { (File::from_raw_fd(0), File::from_raw_fd(1)) };
    let mut up = socket.try_clone().map_err(|e| e.to_string())?;
    thread::spawn(move || {
        pump(&mut stdin, &mut up);
        let _ = up.shutdown(Shutdown::Both);
    });
    pump(&mut &socket, &mut stdout);
    exit(0)
}

/// Not `io::copy`: on Linux that splices between the socket and sshd's
/// pipes, which was measured to hold the latest frames back until more
/// data followed, seconds later.
fn pump(from: &mut dyn Read, to: &mut dyn Write) {
    let mut buf = vec![0u8; 64 << 10];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
}
