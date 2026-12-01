//! Wire format shared by peer links (through `ssh host cliperr bridge`) and
//! local control clients: `[tag: u8][len: u32 BE][payload]`.

use std::io::{self, Read, Write};

pub const VERSION: u32 = 1;
/// Upper bound for a single frame, and so for a synced text or image.
pub const MAX_FRAME: usize = 64 << 20;
pub const CHUNK: usize = 256 << 10;

#[derive(Debug, PartialEq)]
pub enum Msg {
    Hello {
        version: u32,
        name: String,
    },
    Ping,
    Text(String),
    /// PNG data.
    Image(Vec<u8>),
    /// Starts a group of `Dir`/`File` entries; `clipboard` says whether the
    /// receiver should put them on its clipboard or keep them as downloads.
    Batch {
        clipboard: bool,
    },
    Dir(String),
    /// Followed by `Chunk`s adding up to `size` bytes.
    File {
        path: String,
        size: u64,
        exec: bool,
    },
    Chunk(Vec<u8>),
    BatchEnd,
    // Control requests, only ever sent by local clients.
    Status,
    Send {
        peer: String,
        paths: Vec<String>,
    },
    Reply {
        ok: bool,
        text: String,
    },
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn text(bytes: &[u8]) -> io::Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| invalid("invalid UTF-8 in message"))
}

pub fn write(w: &mut dyn Write, msg: &Msg) -> io::Result<()> {
    let mut small = Vec::new();
    let (tag, payload): (u8, &[u8]) = match msg {
        Msg::Hello { version, name } => {
            small.extend(version.to_be_bytes());
            small.extend(name.as_bytes());
            (1, &small)
        }
        Msg::Ping => (2, &[]),
        Msg::Text(s) => (3, s.as_bytes()),
        Msg::Image(data) => (4, data),
        Msg::Batch { clipboard } => {
            small.push(*clipboard as u8);
            (5, &small)
        }
        Msg::Dir(path) => (6, path.as_bytes()),
        Msg::File { path, size, exec } => {
            small.extend(size.to_be_bytes());
            small.push(*exec as u8);
            small.extend(path.as_bytes());
            (7, &small)
        }
        Msg::Chunk(data) => (8, data),
        Msg::BatchEnd => (9, &[]),
        Msg::Status => (20, &[]),
        Msg::Send { peer, paths } => {
            small.extend(peer.as_bytes());
            for path in paths {
                small.push(0);
                small.extend(path.as_bytes());
            }
            (21, &small)
        }
        Msg::Reply { ok, text } => {
            small.push(*ok as u8);
            small.extend(text.as_bytes());
            (22, &small)
        }
    };
    if payload.len() > MAX_FRAME {
        return Err(invalid("message too large"));
    }
    let mut head = [tag, 0, 0, 0, 0];
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read(r: &mut dyn Read) -> io::Result<Msg> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
    if len > MAX_FRAME {
        return Err(invalid(
            "frame too large (is the remote shell printing on startup?)",
        ));
    }
    let mut p = vec![0u8; len];
    r.read_exact(&mut p)?;
    let flag = |p: &[u8]| {
        p.first()
            .map(|b| *b != 0)
            .ok_or_else(|| invalid("short message"))
    };
    Ok(match head[0] {
        1 if len >= 4 => Msg::Hello {
            version: u32::from_be_bytes(p[..4].try_into().unwrap()),
            name: text(&p[4..])?,
        },
        2 => Msg::Ping,
        3 => Msg::Text(String::from_utf8(p).map_err(|_| invalid("invalid UTF-8 in text"))?),
        4 => Msg::Image(p),
        5 => Msg::Batch {
            clipboard: flag(&p)?,
        },
        6 => Msg::Dir(text(&p)?),
        7 if len >= 9 => Msg::File {
            size: u64::from_be_bytes(p[..8].try_into().unwrap()),
            exec: p[8] != 0,
            path: text(&p[9..])?,
        },
        8 => Msg::Chunk(p),
        9 => Msg::BatchEnd,
        20 => Msg::Status,
        21 => {
            let mut parts = p.split(|b| *b == 0).map(text);
            Msg::Send {
                peer: parts.next().unwrap()?,
                paths: parts.collect::<io::Result<_>>()?,
            }
        }
        22 => Msg::Reply {
            ok: flag(&p)?,
            text: text(&p[1..])?,
        },
        _ => {
            return Err(invalid(
                "unexpected data (is the remote shell printing on startup?)",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let msgs = [
            Msg::Hello {
                version: VERSION,
                name: "dom-pc".into(),
            },
            Msg::Ping,
            Msg::Text("zażółć gęślą jaźń\n".into()),
            Msg::Image(vec![0, 1, 2, 255]),
            Msg::Batch { clipboard: true },
            Msg::Dir("a/b".into()),
            Msg::File {
                path: "a/b/c.txt".into(),
                size: 1 << 40,
                exec: true,
            },
            Msg::Chunk(vec![7; 1000]),
            Msg::BatchEnd,
            Msg::Status,
            Msg::Send {
                peer: String::new(),
                paths: vec!["/tmp/a b".into(), "/x".into()],
            },
            Msg::Send {
                peer: "pc".into(),
                paths: vec![],
            },
            Msg::Reply {
                ok: false,
                text: "nope".into(),
            },
        ];
        let mut wire = Vec::new();
        for msg in &msgs {
            write(&mut wire, msg).unwrap();
        }
        let mut r = &wire[..];
        for msg in &msgs {
            assert_eq!(&read(&mut r).unwrap(), msg);
        }
        assert!(r.is_empty());
    }

    #[test]
    fn rejects_garbage() {
        assert!(read(&mut &b"Last login: Tue Dec  1"[..]).is_err());
        assert!(read(&mut &[3u8, 0xff, 0xff, 0xff, 0xff][..]).is_err());
        assert!(read(&mut &[7u8, 0, 0, 0, 1, 0][..]).is_err());
    }
}
