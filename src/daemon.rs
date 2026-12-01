//! The sync daemon: watches the local clipboard, keeps a link to every
//! configured peer (`ssh host cliperr bridge`), accepts links peers open to
//! us through the local socket, and answers control requests on that socket.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, UdpSocket},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    clipboard::{self, Clip},
    config::{self, Config, Peer},
    proto::{self, CHUNK, MAX_FRAME, Msg, VERSION},
};

const PING: Duration = Duration::from_secs(5);
/// A link that delivered nothing for this long is dead, whatever ssh thinks.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Where daemons announce themselves to the local network.
const DISCOVERY_PORT: u16 = 47823;
const BEACON: Duration = Duration::from_secs(5);
/// A daemon not heard for this long has left the network.
const GONE: Duration = Duration::from_secs(20);
/// Bounds of the pause between ssh attempts to a found daemon that fail.
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);

pub struct Daemon {
    cfg: RwLock<Config>,
    config_error: Mutex<Option<String>>,
    links: Mutex<Vec<Arc<Link>>>,
    /// Last connection problem per configured host.
    problems: Mutex<BTreeMap<String, String>>,
    /// Daemons heard on the local network, by name.
    found: Mutex<BTreeMap<String, Found>>,
    /// Hash of the clip last seen on or put on the local clipboard.
    last_clip: Mutex<u64>,
    /// Bumped when the peer list changes; connectors of older generations exit.
    generation: AtomicU64,
    on_change: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// A daemon heard on the local network.
struct Found {
    /// `user@address`, what we dial.
    dest: String,
    seen: Instant,
    /// A dial to it is in progress, or the link that came of it is up.
    busy: bool,
    retry_at: Instant,
    retry_in: Duration,
    problem: Option<String>,
}

/// The announcement: `cliperr1`, the daemon's name and the user to ssh in as.
fn beacon(name: &str, user: &str) -> String {
    format!("cliperr1\n{name}\n{user}")
}

/// Anyone on the network can send one, so nothing in it is trusted: the
/// name is only displayed, and the user becomes part of an ssh destination.
fn parse_beacon(datagram: &[u8]) -> Option<(String, String)> {
    let mut lines = std::str::from_utf8(datagram).ok()?.split('\n');
    if lines.next()? != "cliperr1" {
        return None;
    }
    let (name, user) = (lines.next()?, lines.next()?);
    let name_ok = !name.is_empty() && name.len() <= 64 && !name.chars().any(char::is_control);
    let user_ok = !user.is_empty()
        && user.len() <= 32
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    (name_ok && user_ok).then(|| (name.to_owned(), user.to_owned()))
}

/// An established connection to a peer, in either direction.
struct Link {
    /// The peer's name, known once it said hello.
    name: OnceLock<String>,
    /// What this link was dialled to, a configured host or a found
    /// `user@address`; `None` for incoming.
    host: Option<String>,
    tx: Mutex<Box<dyn Write + Send>>,
    kill: Box<dyn Fn() + Send + Sync>,
    last_rx: Mutex<Instant>,
    alive: AtomicBool,
    timed_out: AtomicBool,
}

impl Link {
    fn name(&self) -> &str {
        self.name.get().map_or("?", String::as_str)
    }

    fn send(&self, msg: &Msg) -> io::Result<()> {
        proto::write(&mut **self.tx.lock().unwrap(), msg)
    }

    fn close(&self) {
        self.alive.store(false, Ordering::Relaxed);
        (self.kill)();
    }

    /// Pings the peer and drops the link when the peer went quiet. A stuck
    /// ssh or a half-open connection otherwise looks connected forever.
    fn keepalive(&self) {
        while self.alive.load(Ordering::Relaxed) {
            thread::sleep(PING);
            if self.last_rx.lock().unwrap().elapsed() > TIMEOUT {
                self.timed_out.store(true, Ordering::Relaxed);
                return self.close();
            }
            // Busy means a transfer is going out, which is traffic enough.
            if let Ok(mut tx) = self.tx.try_lock()
                && proto::write(&mut **tx, &Msg::Ping).is_err()
            {
                return self.close();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Level {
    /// Sync switched off.
    Paused,
    /// Nothing configured and nobody connected to us.
    Idle,
    Connected,
    /// Connected to some peers, still trying others.
    Partial,
    Disconnected,
}

pub struct Snapshot {
    pub name: String,
    pub enabled: bool,
    pub level: Level,
    /// One human-readable line per peer.
    pub peers: Vec<String>,
}

impl Snapshot {
    pub fn summary(&self) -> &'static str {
        match self.level {
            Level::Paused => "paused",
            Level::Idle => "waiting for peers",
            Level::Connected => "connected",
            Level::Partial => "partially connected",
            Level::Disconnected => "disconnected",
        }
    }
}

/// Files being received from one peer.
struct Batch {
    clipboard: bool,
    /// Receive and throw away: the sender does not know our settings.
    discard: bool,
    dir: PathBuf,
    /// Top-level names as sent, mapped to the names used locally.
    roots: Vec<(String, PathBuf)>,
    file: Option<(File, PathBuf, u64)>,
}

impl Batch {
    /// Maps a path sent by the peer into `dir`, refusing anything that would
    /// escape it.
    fn resolve(&mut self, rel: &str) -> io::Result<PathBuf> {
        let mut parts = Path::new(rel).components();
        let Some(Component::Normal(first)) = parts.next() else {
            return Err(invalid("bad path from peer"));
        };
        let first = first.to_string_lossy().into_owned();
        let root = match self.roots.iter().find(|(sent, _)| *sent == first) {
            Some((_, local)) => local.clone(),
            None => {
                let local = unused_path(&self.dir, &first);
                self.roots.push((first, local.clone()));
                local
            }
        };
        let rest = parts.as_path();
        if !rest.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(invalid("bad path from peer"));
        }
        // Joining an empty path would leave a trailing slash.
        Ok(if rest.as_os_str().is_empty() {
            root
        } else {
            root.join(rest)
        })
    }

    /// Removes what a broken transfer left behind.
    fn abort(self) {
        if self.discard {
        } else if self.clipboard {
            let _ = fs::remove_dir_all(&self.dir);
        } else if let Some((_, path, _)) = self.file {
            let _ = fs::remove_file(path);
        }
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

/// `dir/name`, or `dir/name (1)` and so on when that already exists.
fn unused_path(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (0..)
        .map(|n| match n {
            0 => dir.join(name),
            n => dir.join(format!("{stem} ({n}){ext}")),
        })
        .find(|p| !p.exists())
        .unwrap()
}

/// Total size of a file or directory tree. Fails early on anything
/// unreadable, before a transfer has started.
fn tree_size(path: &Path) -> io::Result<u64> {
    let meta = fs::metadata(path)?;
    if !meta.is_dir() {
        return File::open(path).map(|_| meta.len());
    }
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        // Symlinks inside directories are skipped: they may loop.
        if !entry.file_type()?.is_symlink() {
            total += tree_size(&entry.path())?;
        }
    }
    Ok(total)
}

fn send_tree(w: &mut dyn Write, src: &Path, rel: &Path) -> io::Result<()> {
    let path = rel
        .to_str()
        .ok_or_else(|| invalid("file name is not UTF-8"))?
        .to_owned();
    let meta = fs::metadata(src)?;
    if meta.is_dir() {
        proto::write(w, &Msg::Dir(path))?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            if !entry.file_type()?.is_symlink() {
                send_tree(w, &entry.path(), &rel.join(entry.file_name()))?;
            }
        }
        return Ok(());
    }
    let mut file = File::open(src)?;
    let exec = meta.permissions().mode() & 0o111 != 0;
    proto::write(
        w,
        &Msg::File {
            path,
            size: meta.len(),
            exec,
        },
    )?;
    let mut left = meta.len();
    while left > 0 {
        let mut chunk = vec![0; left.min(CHUNK as u64) as usize];
        file.read_exact(&mut chunk)?;
        left -= chunk.len() as u64;
        proto::write(w, &Msg::Chunk(chunk))?;
    }
    Ok(())
}

impl Daemon {
    /// Binds the control socket and starts all background threads.
    pub fn start() -> Result<Arc<Self>, String> {
        let socket = config::socket_path();
        let dir = socket.parent().unwrap();
        fs::create_dir_all(dir)
            .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        if UnixStream::connect(&socket).is_ok() {
            return Err("already running".into());
        }
        let _ = fs::remove_file(&socket);
        let listener =
            UnixListener::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;

        let (cfg, config_error) = match Config::load() {
            Ok(cfg) => (cfg, None),
            Err(e) => (Config::default(), Some(e)),
        };
        let daemon = Arc::new(Self {
            cfg: RwLock::new(cfg),
            config_error: Mutex::new(config_error),
            links: Mutex::default(),
            problems: Mutex::default(),
            found: Mutex::default(),
            last_clip: Mutex::new(0),
            generation: AtomicU64::new(0),
            on_change: OnceLock::new(),
        });
        // Files a previous run put on the clipboard.
        let _ = fs::remove_dir_all(config::cache_dir());
        daemon.start_connectors();

        let d = daemon.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let d = d.clone();
                thread::spawn(move || d.serve(stream));
            }
        });
        let d = daemon.clone();
        thread::spawn(move || clipboard::watch(|clip, concealed| d.local_clip(clip, concealed)));
        let d = daemon.clone();
        thread::spawn(move || d.discover());
        let d = daemon.clone();
        thread::spawn(move || {
            let modified = || fs::metadata(config::path()).and_then(|m| m.modified()).ok();
            let mut seen = modified();
            loop {
                thread::sleep(Duration::from_secs(1));
                let now = modified();
                if now != seen {
                    seen = now;
                    d.reload();
                }
            }
        });
        Ok(daemon)
    }

    /// Registers the tray's refresh hook.
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.on_change.get() {
            f();
        }
    }

    fn cfg(&self) -> Config {
        self.cfg.read().unwrap().clone()
    }

    pub fn snapshot(&self) -> Snapshot {
        let cfg = self.cfg();
        let links = self.links.lock().unwrap();
        let problems = self.problems.lock().unwrap();
        let found = self.found.lock().unwrap();
        let configured = |host: &str| cfg.peers.iter().any(|p| p.enabled && p.host == host);
        let mut peers = Vec::new();
        let mut missing = false;
        if let Some(e) = &*self.config_error.lock().unwrap() {
            // The parser's message goes on for lines; the first one locates it.
            peers.push(format!(
                "config error: {}",
                e.lines().next().unwrap_or_default()
            ));
        }
        for peer in cfg.peers.iter().filter(|p| p.enabled) {
            let state = match links.iter().find(|l| l.host.as_deref() == Some(&peer.host)) {
                Some(link) => format!("connected ({})", link.name()),
                None => {
                    missing = true;
                    problems
                        .get(&peer.host)
                        .cloned()
                        .unwrap_or_else(|| "connecting…".into())
                }
            };
            peers.push(format!("{}: {state}", peer.host));
        }
        for link in links.iter() {
            match &link.host {
                Some(host) if configured(host) => {}
                Some(_) => peers.push(format!("{}: connected (found on the network)", link.name())),
                None => peers.push(format!("{}: connected (incoming)", link.name())),
            }
        }
        // Found but not connected: usually ssh does not trust it yet. Not
        // counted as missing, it may well be someone else's machine.
        for (name, f) in found.iter() {
            if !links.iter().any(|l| l.name() == name) {
                let state = f.problem.as_deref().unwrap_or("connecting…");
                peers.push(format!("{name}: found at {}, {state}", f.dest));
            }
        }
        let level = match (cfg.enabled, links.is_empty(), missing) {
            (false, ..) => Level::Paused,
            (true, true, false) => Level::Idle,
            (true, true, true) => Level::Disconnected,
            (true, false, true) => Level::Partial,
            (true, false, false) => Level::Connected,
        };
        Snapshot {
            name: cfg.name(),
            enabled: cfg.enabled,
            level,
            peers,
        }
    }

    /// Flips the master switch, persistently.
    pub fn set_enabled(self: &Arc<Self>, enabled: bool) {
        // From the file, not from memory: it may hold edits we failed to parse.
        if let Ok(mut cfg) = Config::load() {
            cfg.enabled = enabled;
            if let Err(e) = cfg.save() {
                eprintln!("cliperr: cannot save config: {e}");
            }
        }
        self.reload();
    }

    fn reload(self: &Arc<Self>) {
        let new = match Config::load() {
            Ok(new) => new,
            Err(e) => {
                eprintln!("cliperr: config error: {e}");
                *self.config_error.lock().unwrap() = Some(e);
                return self.changed();
            }
        };
        *self.config_error.lock().unwrap() = None;
        let old = std::mem::replace(&mut *self.cfg.write().unwrap(), new.clone());
        if old.peers != new.peers || old.name() != new.name() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            // Incoming links only need a new hello when our name changed.
            let rename = old.name() != new.name();
            for link in self
                .links
                .lock()
                .unwrap()
                .iter()
                .filter(|l| rename || l.host.is_some())
            {
                link.close();
            }
            self.problems.lock().unwrap().clear();
            self.start_connectors();
        }
        if old.discovery && !new.discovery {
            self.found.lock().unwrap().clear();
            let kept = |host: &str| new.peers.iter().any(|p| p.enabled && p.host == host);
            for link in self.links.lock().unwrap().iter() {
                if link.host.as_deref().is_some_and(|host| !kept(host)) {
                    link.close();
                }
            }
        }
        self.changed();
    }

    /// Announces this daemon on the local network and dials the ones it
    /// hears. Runs for the life of the daemon, idle while switched off.
    fn discover(self: Arc<Self>) {
        loop {
            if !self.cfg().discovery {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).and_then(|s| {
                s.set_broadcast(true)?;
                s.set_read_timeout(Some(Duration::from_secs(1)))?;
                Ok(s)
            });
            let socket = match socket {
                Ok(socket) => socket,
                Err(e) => {
                    eprintln!("cliperr: discovery: cannot listen on UDP {DISCOVERY_PORT}: {e}");
                    thread::sleep(Duration::from_secs(30));
                    continue;
                }
            };
            let mut announced: Option<Instant> = None;
            while self.cfg().discovery {
                if announced.is_none_or(|at| at.elapsed() >= BEACON) {
                    announced = Some(Instant::now());
                    // ponytail: the limited broadcast leaves through the
                    // default interface only; walk getifaddrs if machines
                    // on a second network ever need to find each other.
                    if let Ok(user) = env::var("USER") {
                        let hello = beacon(&self.cfg().name(), &user);
                        if let Err(e) =
                            socket.send_to(hello.as_bytes(), (Ipv4Addr::BROADCAST, DISCOVERY_PORT))
                        {
                            eprintln!("cliperr: discovery: cannot announce: {e}");
                        }
                    }
                    let mut found = self.found.lock().unwrap();
                    let before = found.len();
                    found.retain(|_, f| f.busy || f.seen.elapsed() < GONE);
                    let left = found.len() != before;
                    drop(found);
                    if left {
                        self.changed();
                    }
                }
                let mut datagram = [0u8; 512];
                if let Ok((len, SocketAddr::V4(from))) = socket.recv_from(&mut datagram) {
                    self.heard(&datagram[..len], *from.ip());
                }
            }
        }
    }

    /// Another daemon announced itself from `from`.
    fn heard(self: &Arc<Self>, datagram: &[u8], from: Ipv4Addr) {
        let Some((name, user)) = parse_beacon(datagram) else {
            return;
        };
        // Our own broadcast comes back too. Routable senders are ignored:
        // this is for the local network only.
        if name == self.cfg().name() || !(from.is_private() || from.is_link_local()) {
            return;
        }
        let dest = format!("{user}@{from}");
        let linked = self.links.lock().unwrap().iter().any(|l| l.name() == name);
        let now = Instant::now();
        let mut found = self.found.lock().unwrap();
        let known = found.contains_key(&name);
        let f = found.entry(name.clone()).or_insert_with(|| Found {
            dest: dest.clone(),
            seen: now,
            busy: false,
            retry_at: now,
            retry_in: RETRY,
            problem: None,
        });
        f.seen = now;
        if f.dest != dest {
            // It moved to another address or user; start over.
            (f.dest, f.retry_at, f.retry_in, f.problem) = (dest.clone(), now, RETRY, None);
        }
        let dial = !linked && !f.busy && now >= f.retry_at;
        f.busy |= dial;
        drop(found);
        if dial {
            let d = self.clone();
            thread::spawn(move || d.dial_found(name, dest));
        }
        if !known {
            self.changed();
        }
    }

    /// One ssh attempt to a found daemon; stays for as long as the link does.
    fn dial_found(self: Arc<Self>, name: String, dest: String) {
        let linked = || self.links.lock().unwrap().iter().any(|l| l.name() == name);
        // Both ends hear each other at about the same time. The one with
        // the larger name lets the other go first, so that there is usually
        // one link between them rather than two.
        if self.cfg().name() > name {
            thread::sleep(Duration::from_secs(2));
        }
        let started = Instant::now();
        let problem = (!linked()).then(|| self.dial(&dest, "cliperr", true));
        if let Some(problem) = &problem {
            eprintln!("cliperr: {name} ({dest}): {problem}");
        }
        if let Some(f) = self.found.lock().unwrap().get_mut(&name) {
            f.busy = false;
            match problem {
                // The other end connected to us in the meantime.
                None => {}
                // A link that had been up: try again soon.
                Some(_) if started.elapsed() > Duration::from_secs(60) => {
                    (f.retry_in, f.problem) = (RETRY, None);
                    f.retry_at = Instant::now() + RETRY;
                }
                // Not let in. Back off, a machine that does not want us
                // should not see an ssh attempt every few seconds.
                Some(problem) => {
                    f.retry_in = (f.retry_in * 2).min(RETRY_MAX);
                    f.retry_at = Instant::now() + f.retry_in;
                    f.problem = Some(
                        if problem.contains("Host key verification failed")
                            || problem.contains("host key is known")
                        {
                            format!("not trusted yet, run `ssh {dest}` once to accept its host key")
                        } else {
                            problem
                        },
                    );
                }
            }
        }
        self.changed();
    }

    fn start_connectors(self: &Arc<Self>) {
        let generation = self.generation.load(Ordering::SeqCst);
        for peer in self
            .cfg()
            .peers
            .into_iter()
            .filter(|p| p.enabled && !p.host.is_empty())
        {
            let d = self.clone();
            thread::spawn(move || d.connector(peer, generation));
        }
    }

    fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }

    /// Keeps one configured peer connected until the peer list changes.
    fn connector(self: Arc<Self>, peer: Peer, generation: u64) {
        let mut delay = 1;
        while self.current(generation) {
            let started = Instant::now();
            let problem = self.dial(&peer.host, &peer.remote_command, false);
            if !self.current(generation) {
                break;
            }
            eprintln!("cliperr: {}: {problem}", peer.host);
            self.problems
                .lock()
                .unwrap()
                .insert(peer.host.clone(), problem);
            self.changed();
            // Back off while it keeps failing, retry quickly after a link
            // that had been up for a while.
            delay = if started.elapsed() > Duration::from_secs(60) {
                1
            } else {
                (delay * 2).min(30)
            };
            for _ in 0..delay {
                if self.current(generation) {
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
    }

    /// Runs one ssh link to its end and says why it ended. `strict` is for
    /// destinations taken from the network rather than from the config:
    /// whatever the user's ssh settings say about unknown host keys, such a
    /// host is only talked to when its key is already known.
    fn dial(self: &Arc<Self>, dest: &str, remote_command: &str, strict: bool) -> String {
        let child = Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
            .args([
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=3",
            ])
            .args(if strict {
                &["-o", "StrictHostKeyChecking=yes"][..]
            } else {
                &[]
            })
            .args(["--", dest, remote_command, "bridge"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => return format!("cannot run ssh: {e}"),
        };
        let stderr = child.stderr.take().unwrap();
        let last_line = thread::spawn(move || {
            BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
                .filter(|l| !l.trim().is_empty())
                .last()
        });
        let (rx, tx) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        let c = child.clone();
        let kill = move || {
            let mut child = c.lock().unwrap();
            // Not reaped yet, so the pid cannot have been reused.
            if let Ok(None) = child.try_wait() {
                // SAFETY: plain kill(2) on our own child.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            }
        };
        let result = self.session(
            Box::new(rx),
            Box::new(tx),
            Box::new(kill),
            Some(dest.to_owned()),
            None,
        );
        let _ = child.lock().unwrap().wait();
        // What ssh or the remote bridge said beats our own EOF error.
        match (last_line.join().ok().flatten(), result) {
            (Some(line), _) => line,
            (None, Err(e)) => e.to_string(),
            (None, Ok(())) => "disconnected".into(),
        }
    }

    /// A connection on the local socket: a peer's bridge or a control client.
    fn serve(self: Arc<Self>, stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let (Ok(mut rx), Ok(mut tx), Ok(killer)) =
            (stream.try_clone(), stream.try_clone(), stream.try_clone())
        else {
            return;
        };
        let reply = |tx: &mut UnixStream, result: Result<String, String>| {
            let (ok, text) = match result {
                Ok(text) => (true, text),
                Err(text) => (false, text),
            };
            let _ = proto::write(tx, &Msg::Reply { ok, text });
        };
        match proto::read(&mut rx) {
            Ok(hello @ Msg::Hello { .. }) => {
                let _ = stream.set_read_timeout(None);
                let kill = Box::new(move || {
                    let _ = killer.shutdown(Shutdown::Both);
                });
                if let Err(e) = self.session(Box::new(rx), Box::new(tx), kill, None, Some(hello)) {
                    eprintln!("cliperr: incoming link closed: {e}");
                }
            }
            Ok(Msg::Status) => {
                let s = self.snapshot();
                let mut text = format!("{}: {}\n", s.name, s.summary());
                for peer in &s.peers {
                    text += &format!("  {peer}\n");
                }
                let connected = matches!(s.level, Level::Connected | Level::Partial);
                reply(&mut tx, if connected { Ok(text) } else { Err(text) });
            }
            Ok(Msg::Send { peer, paths }) => {
                let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                let peer = Some(peer).filter(|p| !p.is_empty());
                reply(&mut tx, self.send_files(&paths, false, peer.as_deref()));
            }
            _ => {}
        }
    }

    /// Runs a peer link until it breaks. `hello` is the peer's greeting when
    /// the caller already read it.
    fn session(
        self: &Arc<Self>,
        mut rx: Box<dyn Read + Send>,
        tx: Box<dyn Write + Send>,
        kill: Box<dyn Fn() + Send + Sync>,
        host: Option<String>,
        hello: Option<Msg>,
    ) -> io::Result<()> {
        let link = Arc::new(Link {
            name: OnceLock::new(),
            host,
            tx: Mutex::new(tx),
            kill,
            last_rx: Mutex::new(Instant::now()),
            alive: AtomicBool::new(true),
            timed_out: AtomicBool::new(false),
        });
        let l = link.clone();
        thread::spawn(move || l.keepalive());

        let mut batch = None;
        let result = (|| -> io::Result<()> {
            let me = self.cfg().name();
            link.send(&Msg::Hello {
                version: VERSION,
                name: me.clone(),
            })?;
            let hello = match hello {
                Some(hello) => hello,
                None => proto::read(&mut rx)?,
            };
            let Msg::Hello { version, name } = hello else {
                return Err(invalid("peer did not say hello"));
            };
            if version != VERSION {
                return Err(invalid(&format!(
                    "peer speaks protocol {version}, we speak {VERSION}"
                )));
            }
            if name == me {
                return Err(invalid("peer has our own name (connected to ourselves?)"));
            }
            let _ = link.name.set(name);
            if let Some(host) = &link.host {
                // Or the next disconnect would show the reason of an old one.
                self.problems.lock().unwrap().remove(host);
            }
            self.links.lock().unwrap().push(link.clone());
            self.changed();
            loop {
                let msg = proto::read(&mut rx)?;
                *link.last_rx.lock().unwrap() = Instant::now();
                self.receive(&link, &mut batch, msg)?;
            }
        })();
        link.close();
        self.links
            .lock()
            .unwrap()
            .retain(|l| !Arc::ptr_eq(l, &link));
        if let Some(batch) = batch {
            batch.abort();
        }
        self.changed();
        // Both show up in the tray, so say what happened rather than how
        // the read failed.
        result.map_err(|e| match e.kind() {
            _ if link.timed_out.load(Ordering::Relaxed) => {
                io::Error::new(io::ErrorKind::TimedOut, "peer stopped responding")
            }
            io::ErrorKind::UnexpectedEof => io::Error::new(e.kind(), "connection closed"),
            _ => e,
        })
    }

    fn receive(&self, link: &Link, batch: &mut Option<Batch>, msg: Msg) -> io::Result<()> {
        let cfg = self.cfg();
        match msg {
            Msg::Ping => {}
            Msg::Text(text) if cfg.enabled && cfg.sync_text => self.apply(Clip::Text(text)),
            Msg::Image(png) if cfg.enabled && cfg.sync_images => self.apply(Clip::Image(png)),
            Msg::Text(_) | Msg::Image(_) => {}
            Msg::Batch { clipboard } => {
                let dir = if clipboard {
                    // A fresh directory per batch: the previous one may still
                    // be on the clipboard, or being pasted from.
                    unused_path(&config::cache_dir(), "files")
                } else {
                    cfg.download_dir()
                };
                let discard = clipboard && !(cfg.enabled && cfg.sync_files);
                if !discard {
                    fs::create_dir_all(&dir)?;
                }
                *batch = Some(Batch {
                    clipboard,
                    discard,
                    dir,
                    roots: Vec::new(),
                    file: None,
                });
            }
            Msg::Dir(path) => {
                let batch = batch
                    .as_mut()
                    .ok_or_else(|| invalid("directory outside a batch"))?;
                if !batch.discard {
                    fs::create_dir_all(batch.resolve(&path)?)?;
                }
            }
            Msg::File { path, size, exec } => {
                let batch = batch
                    .as_mut()
                    .ok_or_else(|| invalid("file outside a batch"))?;
                if batch.file.is_some() {
                    return Err(invalid("file started before the previous one ended"));
                }
                if batch.discard {
                    return Ok(());
                }
                let dest = batch.resolve(&path)?;
                fs::create_dir_all(dest.parent().unwrap())?;
                let file = File::create(&dest)?;
                if exec {
                    file.set_permissions(fs::Permissions::from_mode(0o755))?;
                }
                if size > 0 {
                    batch.file = Some((file, dest, size));
                }
            }
            Msg::Chunk(data) => {
                let batch = batch
                    .as_mut()
                    .ok_or_else(|| invalid("data outside a batch"))?;
                if batch.discard {
                    return Ok(());
                }
                let (file, _, left) = batch
                    .file
                    .as_mut()
                    .ok_or_else(|| invalid("data without a file"))?;
                *left = left
                    .checked_sub(data.len() as u64)
                    .ok_or_else(|| invalid("more data than announced"))?;
                file.write_all(&data)?;
                if *left == 0 {
                    batch.file = None;
                }
            }
            Msg::BatchEnd => {
                let done = batch
                    .take()
                    .ok_or_else(|| invalid("batch end without a batch"))?;
                if done.file.is_some() {
                    return Err(invalid("batch ended in the middle of a file"));
                }
                if done.discard || done.roots.is_empty() {
                    done.abort();
                } else if done.clipboard {
                    self.apply(Clip::Files(
                        done.roots.iter().map(|(_, p)| p.clone()).collect(),
                    ));
                    // Earlier batches are no longer on the clipboard.
                    for old in fs::read_dir(config::cache_dir())
                        .into_iter()
                        .flatten()
                        .flatten()
                    {
                        if old.path() != done.dir {
                            let _ = fs::remove_dir_all(old.path());
                        }
                    }
                } else if cfg.notifications {
                    let what = match &done.roots[..] {
                        [(name, _)] => name.clone(),
                        roots => format!("{} items", roots.len()),
                    };
                    clipboard::notify(&format!(
                        "Received {what} from {} in {}",
                        link.name(),
                        done.dir.display()
                    ));
                }
            }
            _ => return Err(invalid("unexpected message from peer")),
        }
        Ok(())
    }

    /// Puts a clip from a peer on the local clipboard.
    fn apply(&self, clip: Clip) {
        // Remembered first, so the watcher recognises its own echo.
        let hash = clip.hash();
        if std::mem::replace(&mut *self.last_clip.lock().unwrap(), hash) == hash {
            return;
        }
        if let Err(e) = clipboard::set(&clip) {
            eprintln!("cliperr: cannot set the clipboard: {e}");
        }
    }

    /// Something new was copied on this machine.
    fn local_clip(&self, clip: Clip, concealed: bool) {
        let hash = clip.hash();
        if std::mem::replace(&mut *self.last_clip.lock().unwrap(), hash) == hash {
            return;
        }
        let cfg = self.cfg();
        if !cfg.enabled
            || (concealed && !cfg.sync_concealed)
            || self.links.lock().unwrap().is_empty()
        {
            return;
        }
        let max = cfg
            .max_size_mb
            .saturating_mul(1 << 20)
            .min(MAX_FRAME as u64) as usize;
        let msg = match clip {
            Clip::Text(text) if cfg.sync_text && text.len() <= max => Msg::Text(text),
            Clip::Image(png) if cfg.sync_images && png.len() <= max => Msg::Image(png),
            Clip::Files(paths) if cfg.sync_files => {
                let size = paths.iter().map(|p| tree_size(p)).sum::<io::Result<u64>>();
                match size {
                    Ok(size) if size <= cfg.max_size_mb.saturating_mul(1 << 20) => {
                        if let Err(e) = self.send_files(&paths, true, None) {
                            eprintln!("cliperr: copied files not sent: {e}");
                        }
                    }
                    Ok(size) => eprintln!(
                        "cliperr: copied files not sent: {} MB is over the limit; use `cliperr send`",
                        size >> 20
                    ),
                    Err(e) => eprintln!("cliperr: copied files not sent: {e}"),
                }
                return;
            }
            _ => return,
        };
        // ponytail: sent from the watcher thread, so one slow peer delays
        // the others; give each link a sender thread if that ever matters.
        for link in self.targets(None) {
            if let Err(e) = link.send(&msg) {
                eprintln!("cliperr: {}: {e}", link.name());
                link.close();
            }
        }
    }

    /// One link per connected peer: two machines that list each other are
    /// connected twice.
    fn targets(&self, only: Option<&str>) -> Vec<Arc<Link>> {
        let mut seen = HashSet::new();
        self.links
            .lock()
            .unwrap()
            .iter()
            .filter(|l| only.is_none_or(|name| l.name() == name || l.host.as_deref() == Some(name)))
            .filter(|l| seen.insert(l.name().to_owned()))
            .cloned()
            .collect()
    }

    fn send_files(
        &self,
        paths: &[PathBuf],
        clipboard: bool,
        peer: Option<&str>,
    ) -> Result<String, String> {
        for path in paths {
            tree_size(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let targets = self.targets(peer);
        if targets.is_empty() {
            return Err(match peer {
                Some(peer) => format!("{peer} is not connected"),
                None => "no peer is connected".into(),
            });
        }
        let mut failed = HashMap::new();
        for link in &targets {
            // The lock is held for the whole batch: nothing may interleave.
            let mut tx = link.tx.lock().unwrap();
            let result = (|| {
                proto::write(&mut **tx, &Msg::Batch { clipboard })?;
                for path in paths {
                    let name = path
                        .file_name()
                        .ok_or_else(|| invalid("path has no file name"))?;
                    send_tree(&mut **tx, path, Path::new(name))?;
                }
                proto::write(&mut **tx, &Msg::BatchEnd)
            })();
            if let Err(e) = result {
                // The stream is in an unknown state now; start over.
                link.close();
                failed.insert(link.name().to_owned(), e.to_string());
            }
        }
        let names = |ok: bool| {
            targets
                .iter()
                .filter(|l| failed.contains_key(l.name()) != ok)
                .map(|l| match failed.get(l.name()) {
                    Some(e) => format!("{} ({e})", l.name()),
                    None => l.name().to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        if failed.is_empty() {
            Ok(format!("sent {} item(s) to {}", paths.len(), names(true)))
        } else {
            Err(format!("failed to send to {}", names(false)))
        }
    }
}

/// Asks the running daemon something over its socket.
pub fn control(request: &Msg) -> Result<String, String> {
    let mut stream = UnixStream::connect(config::socket_path())
        .map_err(|e| format!("the cliperr daemon is not running ({e})"))?;
    proto::write(&mut stream, request).map_err(|e| e.to_string())?;
    match proto::read(&mut stream) {
        Ok(Msg::Reply { ok: true, text }) => Ok(text),
        Ok(Msg::Reply { ok: false, text }) => Err(text),
        Ok(_) => Err("unexpected reply from the daemon".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacons_are_checked() {
        let parsed = |s: &str| parse_beacon(s.as_bytes());
        assert_eq!(
            parsed(&beacon("Dom's Mac", "dom.g_1")),
            Some(("Dom's Mac".into(), "dom.g_1".into()))
        );
        for bad in [
            "",
            "cliperr2\npc\ndom",
            "cliperr1\npc",
            "cliperr1\n\ndom",
            "cliperr1\npc\n",
            "cliperr1\npc\n-oProxyCommand=x",
            "cliperr1\npc\ndom@evil",
            "cliperr1\npc\ndom host",
            "cliperr1\np\tc\ndom",
        ] {
            assert_eq!(parsed(bad), None, "{bad:?}");
        }
        assert_eq!(parse_beacon(&[0xff, 0xfe]), None);
    }

    #[test]
    fn received_paths_stay_inside_the_target() {
        let dir = std::env::temp_dir().join(format!("cliperr-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("taken.txt")).unwrap();
        let mut batch = Batch {
            clipboard: false,
            discard: false,
            dir: dir.clone(),
            roots: Vec::new(),
            file: None,
        };
        assert_eq!(batch.resolve("a/b/c").unwrap(), dir.join("a/b/c"));
        assert_eq!(
            batch.resolve("taken.txt").unwrap(),
            dir.join("taken (1).txt")
        );
        // The same sent name keeps mapping to the same local name.
        assert_eq!(
            batch.resolve("taken.txt/x").unwrap(),
            dir.join("taken (1).txt/x")
        );
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/./b/../../../x"] {
            assert!(batch.resolve(bad).is_err(), "{bad}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
