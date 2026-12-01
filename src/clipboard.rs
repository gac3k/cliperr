//! Reading, watching and setting the system clipboard: NSPasteboard on macOS,
//! wl-clipboard (the data-control protocol) on Wayland.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::PathBuf,
    process::Command,
};

pub enum Clip {
    Text(String),
    /// PNG data.
    Image(Vec<u8>),
    /// Copied files and directories, as local paths.
    Files(Vec<PathBuf>),
}

impl Clip {
    /// Identifies the content, to tell a clip a peer just sent us (and that
    /// the watcher then reports back) from a new local copy.
    pub fn hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        match self {
            Clip::Text(s) => (0, s).hash(&mut h),
            Clip::Image(data) => (1, data).hash(&mut h),
            Clip::Files(paths) => {
                2.hash(&mut h);
                for path in paths {
                    let meta = std::fs::metadata(path).ok();
                    (path, meta.as_ref().map(|m| (m.len(), m.modified().ok()))).hash(&mut h);
                }
            }
        }
        h.finish()
    }
}

pub use platform::{set, watch};

pub fn notify(message: &str) {
    #[cfg(target_os = "macos")]
    let result = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 1 of argv) with title \"cliperr\"",
            "-e",
            "end run",
            message,
        ])
        .output();
    #[cfg(not(target_os = "macos"))]
    let result = Command::new("notify-send")
        .args(["--app-name=cliperr", "cliperr", message])
        .output();
    if let Err(e) = result {
        eprintln!("cliperr: notification failed: {e}");
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{env, path::PathBuf, thread, time::Duration};

    use objc2::{rc::Retained, rc::autoreleasepool, runtime::ProtocolObject};
    use objc2_app_kit::{
        NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypeFileURL,
        NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting,
    };
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL};

    use super::*;

    fn pasteboard() -> Retained<NSPasteboard> {
        // A private pasteboard for tests, so they leave the real one alone.
        match env::var("CLIPERR_PASTEBOARD") {
            Ok(name) => NSPasteboard::pasteboardWithName(&NSString::from_str(&name)),
            Err(_) => NSPasteboard::generalPasteboard(),
        }
    }

    /// Calls `on_change(clip, concealed)` for every new clipboard content.
    /// NSPasteboard has no change notification; the change count is cheap.
    pub fn watch(mut on_change: impl FnMut(Clip, bool)) -> ! {
        let mut last = pasteboard().changeCount();
        loop {
            thread::sleep(Duration::from_millis(400));
            autoreleasepool(|_| {
                let pb = pasteboard();
                let count = pb.changeCount();
                if count != last {
                    last = count;
                    if let Some((clip, concealed)) = read(&pb) {
                        on_change(clip, concealed);
                    }
                }
            });
        }
    }

    fn read(pb: &NSPasteboard) -> Option<(Clip, bool)> {
        let concealed = pb
            .types()?
            .iter()
            .any(|t| t.to_string() == "org.nspasteboard.ConcealedType");
        let files: Vec<PathBuf> = pb
            .pasteboardItems()
            .iter()
            .flatten()
            .filter_map(|item| {
                // Finder copies file reference URLs (file:///.file/id=…).
                let url = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
                let path = NSURL::URLWithString(&url)?.filePathURL()?.path()?;
                Some(PathBuf::from(path.to_string()))
            })
            .collect();
        let clip = if !files.is_empty() {
            Clip::Files(files)
        } else if let Some(text) = pb.stringForType(unsafe { NSPasteboardTypeString }) {
            Clip::Text(text.to_string())
        } else if let Some(png) = pb.dataForType(unsafe { NSPasteboardTypePNG }) {
            Clip::Image(png.to_vec())
        } else {
            let tiff = pb.dataForType(unsafe { NSPasteboardTypeTIFF })?;
            let png = unsafe {
                NSBitmapImageRep::imageRepWithData(&tiff)?.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )?
            };
            Clip::Image(png.to_vec())
        };
        Some((clip, concealed))
    }

    pub fn set(clip: &Clip) -> io::Result<()> {
        let ok = autoreleasepool(|_| {
            let pb = pasteboard();
            pb.clearContents();
            match clip {
                Clip::Text(text) => pb.setString_forType(&NSString::from_str(text), unsafe {
                    NSPasteboardTypeString
                }),
                Clip::Image(png) => pb.setData_forType(Some(&NSData::with_bytes(png)), unsafe {
                    NSPasteboardTypePNG
                }),
                Clip::Files(paths) => {
                    let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
                        .iter()
                        .map(|p| {
                            let path = NSString::from_str(&p.to_string_lossy());
                            ProtocolObject::from_retained(NSURL::fileURLWithPath(&path))
                        })
                        .collect();
                    pb.writeObjects(&NSArray::from_retained_slice(&urls))
                }
            }
        });
        if ok {
            Ok(())
        } else {
            Err(io::Error::other("the pasteboard rejected the content"))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::{
        env,
        io::{BufRead, BufReader, Read, Write},
        process::{Child, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    const TEXT_TYPES: [&str; 5] = [
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
        "STRING",
        "TEXT",
    ];

    /// Calls `on_change(clip, concealed)` for every new clipboard content.
    pub fn watch(mut on_change: impl FnMut(Clip, bool)) -> ! {
        let tick = env::current_exe().expect("own executable path");
        loop {
            // wl-paste runs `cliperr _tick` on every selection change; that
            // prints one line into the pipe we hold.
            let child = Command::new("wl-paste")
                .arg("--watch")
                .arg(&tick)
                .arg("_tick")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn();
            match child {
                Ok(mut child) => {
                    for _ in BufReader::new(child.stdout.take().unwrap())
                        .lines()
                        .map_while(Result::ok)
                    {
                        if let Some((clip, concealed)) = read() {
                            on_change(clip, concealed);
                        }
                    }
                    let _ = child.wait();
                    eprintln!("cliperr: wl-paste --watch exited, retrying");
                }
                Err(e) => eprintln!("cliperr: cannot run wl-paste: {e}"),
            }
            // No compositor yet, or one without the data-control protocol.
            thread::sleep(Duration::from_secs(5));
        }
    }

    /// wl-paste blocks for as long as the application owning the selection
    /// does not answer, which must not wedge the watcher.
    fn output(mut child: Child) -> Option<Vec<u8>> {
        let mut stdout = child.stdout.take()?;
        let reader = thread::spawn(move || {
            let mut data = Vec::new();
            stdout.read_to_end(&mut data).map(|_| data)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!("cliperr: wl-paste timed out");
                    return None;
                }
            }
        };
        let data = reader.join().ok()?.ok()?;
        status.success().then_some(data)
    }

    fn paste(args: &[&str]) -> Option<Vec<u8>> {
        let child = Command::new("wl-paste")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        output(child.ok()?)
    }

    fn read() -> Option<(Clip, bool)> {
        let types = String::from_utf8(paste(&["--list-types"])?).ok()?;
        let has = |t: &str| types.lines().any(|l| l == t);
        let concealed = has("x-kde-passwordManagerHint");
        if has("text/uri-list") {
            let list =
                String::from_utf8(paste(&["--no-newline", "--type", "text/uri-list"])?).ok()?;
            let files: Vec<PathBuf> = list.lines().filter_map(uri_to_path).collect();
            if !files.is_empty() {
                return Some((Clip::Files(files), concealed));
            }
        }
        if let Some(t) = TEXT_TYPES.into_iter().find(|t| has(t)) {
            let text = paste(&["--no-newline", "--type", t])?;
            return Some((
                Clip::Text(String::from_utf8_lossy(&text).into_owned()),
                concealed,
            ));
        }
        if has("image/png") {
            return Some((Clip::Image(paste(&["--type", "image/png"])?), concealed));
        }
        None
    }

    pub fn set(clip: &Clip) -> io::Result<()> {
        let uris;
        let (mime, data) = match clip {
            Clip::Text(text) => (TEXT_TYPES[0], text.as_bytes()),
            Clip::Image(png) => ("image/png", &png[..]),
            Clip::Files(paths) => {
                uris = paths
                    .iter()
                    .map(|p| path_to_uri(p) + "\r\n")
                    .collect::<String>();
                ("text/uri-list", uris.as_bytes())
            }
        };
        // wl-copy reads stdin, then keeps serving the selection in the
        // background; the foreground process exits right away.
        let mut child = Command::new("wl-copy")
            .args(["--type", mime])
            .stdin(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(data)?;
        if child.wait()?.success() {
            Ok(())
        } else {
            Err(io::Error::other("wl-copy failed"))
        }
    }

    fn uri_to_path(uri: &str) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let path = uri.trim().strip_prefix("file://")?;
        if !path.starts_with('/') {
            return None;
        }
        let mut bytes = Vec::with_capacity(path.len());
        let mut rest = path.as_bytes();
        while let [first, tail @ ..] = rest {
            let hex = tail
                .get(..2)
                .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
            match (first, hex) {
                (b'%', Some(byte)) => {
                    bytes.push(byte);
                    rest = &tail[2..];
                }
                _ => {
                    bytes.push(*first);
                    rest = tail;
                }
            }
        }
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }

    fn path_to_uri(path: &std::path::Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut uri = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                uri.push(b as char);
            } else {
                uri.push_str(&format!("%{b:02X}"));
            }
        }
        uri
    }

    #[cfg(test)]
    #[test]
    fn uri_roundtrip() {
        let path = PathBuf::from("/home/dom/Zażółć gęślą/100% a+b#1.txt");
        let uri = path_to_uri(&path);
        assert_eq!(
            uri,
            "file:///home/dom/Za%C5%BC%C3%B3%C5%82%C4%87%20g%C4%99%C5%9Bl%C4%85/100%25%20a%2Bb%231.txt"
        );
        assert_eq!(uri_to_path(&uri), Some(path));
        assert_eq!(
            uri_to_path("file:///tmp/a%2"),
            Some(PathBuf::from("/tmp/a%2"))
        );
        assert_eq!(uri_to_path("sftp://host/x"), None);
        assert_eq!(uri_to_path("file://host/x"), None);
    }
}
