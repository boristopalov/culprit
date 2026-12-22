//! Decoder for the byte stream of `/dev/fsevents`.
//!
//! Layout follows `copy_out_kfse` in xnu's `bsd/vfs/vfs_fsevents.c`, with
//! FSEVENTS_WANT_COMPACT_EVENTS enabled:
//!
//!   i32 type, i32 pid, { u16 arg_type, u16 len, bytes[len] }*, u16 DONE
//!
//! The kernel only returns whole events per read, so no state spans buffers.

pub const CREATE_FILE: i32 = 0;
pub const DELETE: i32 = 1;
pub const RENAME: i32 = 3;
pub const CONTENT_MODIFIED: i32 = 4;
pub const EXCHANGE: i32 = 5;
pub const CLONE: i32 = 14;
pub const DROPPED: i32 = 999;

const ARG_STRING: u16 = 0x0002;
const ARG_FINFO: u16 = 0x000c;
const ARG_DONE: u16 = 0xb33f;

pub const MODE_HLINK: u32 = 1 << 31;
pub const MODE_LAST_HLINK: u32 = 1 << 30;
pub const MODE_CLONE: u32 = 1 << 27;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub ino: u64,
    pub dev: i32,
    pub mode: u32,
}

impl Info {
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    /// A name was removed but other hard links keep the data alive.
    pub fn still_linked(&self) -> bool {
        self.mode & MODE_HLINK != 0 && self.mode & MODE_LAST_HLINK == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event<'a> {
    pub kind: i32,
    pub pid: i32,
    pub path: &'a str,
    pub info: Info,
    /// Renames and clones carry a destination.
    pub dest: Option<&'a str>,
    /// Rename: the file that was replaced, if any. Clone: the new file.
    pub dest_info: Option<Info>,
}

pub struct Events<'a> {
    buf: &'a [u8],
}

pub fn decode(buf: &[u8]) -> Events<'_> {
    Events { buf }
}

impl<'a> Events<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.buf.split_first_chunk::<N>()?;
        self.buf = rest;
        Some(*head)
    }

    fn event(&mut self) -> Option<Event<'a>> {
        let mut ev = Event {
            kind: i32::from_ne_bytes(self.take()?) & 0x0fff,
            pid: i32::from_ne_bytes(self.take()?),
            ..Default::default()
        };
        let mut strings = 0;
        loop {
            let arg = u16::from_ne_bytes(self.take()?);
            if arg == ARG_DONE {
                return Some(ev);
            }
            let len = u16::from_ne_bytes(self.take()?) as usize;
            let (data, rest) = self.buf.split_at_checked(len)?;
            self.buf = rest;
            match arg {
                ARG_STRING => {
                    let end = data.iter().position(|b| *b == 0).unwrap_or(len);
                    let s = std::str::from_utf8(&data[..end]).unwrap_or("");
                    let s = strip_data_volume(s);
                    if strings == 0 {
                        ev.path = s;
                    } else {
                        ev.dest = Some(s);
                    }
                    strings += 1;
                }
                ARG_FINFO if len >= 16 => {
                    let info = Info {
                        ino: u64::from_ne_bytes(data[..8].try_into().unwrap()),
                        dev: i32::from_ne_bytes(data[8..12].try_into().unwrap()),
                        mode: u32::from_ne_bytes(data[12..16].try_into().unwrap()),
                    };
                    if strings <= 1 {
                        ev.info = info;
                    } else {
                        ev.dest_info = Some(info);
                    }
                }
                _ => {}
            }
        }
    }
}

impl<'a> Iterator for Events<'a> {
    type Item = Event<'a>;
    fn next(&mut self) -> Option<Event<'a>> {
        let ev = self.event();
        if ev.is_none() {
            self.buf = &[]; // Malformed tail: stop instead of resyncing on garbage.
        }
        ev
    }
}

/// The data volume is mounted at a path nobody types; show the firmlinked one.
pub fn strip_data_volume(path: &str) -> &str {
    match path.strip_prefix("/System/Volumes/Data") {
        Some(rest) if rest.starts_with('/') => rest,
        _ => path,
    }
}

/// Test helper: encodes an event the way the kernel does.
pub fn encode(out: &mut Vec<u8>, kind: i32, pid: i32, args: &[(&str, Option<Info>)]) {
    out.extend(kind.to_ne_bytes());
    out.extend(pid.to_ne_bytes());
    for (path, info) in args {
        out.extend(ARG_STRING.to_ne_bytes());
        out.extend((path.len() as u16 + 1).to_ne_bytes());
        out.extend(path.as_bytes());
        out.push(0);
        if let Some(i) = info {
            out.extend(ARG_FINFO.to_ne_bytes());
            out.extend(24u16.to_ne_bytes());
            out.extend(i.ino.to_ne_bytes());
            out.extend(i.dev.to_ne_bytes());
            out.extend(i.mode.to_ne_bytes());
            out.extend([0; 8]); // uid, document_id
        }
    }
    out.extend(5u16.to_ne_bytes()); // FSE_ARG_INT64: timestamp
    out.extend(8u16.to_ne_bytes());
    out.extend([0; 8]);
    out.extend(ARG_DONE.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: Info = Info { ino: 42, dev: 7, mode: 0o100644 };

    #[test]
    fn decodes_a_batch() {
        let mut b = Vec::new();
        encode(&mut b, CONTENT_MODIFIED, 10, &[("/System/Volumes/Data/Users/a/x", Some(F))]);
        // Dropped marker: header and DONE only.
        b.extend(DROPPED.to_ne_bytes());
        b.extend(0i32.to_ne_bytes());
        b.extend(ARG_DONE.to_ne_bytes());
        encode(&mut b, RENAME, 11, &[("/a", Some(F)), ("/b", None)]);
        let evs: Vec<_> = decode(&b).collect();
        assert_eq!(evs.len(), 3);
        assert_eq!((evs[0].path, evs[0].pid, evs[0].info), ("/Users/a/x", 10, F));
        assert_eq!(evs[1].kind, DROPPED);
        assert_eq!((evs[2].path, evs[2].dest, evs[2].dest_info), ("/a", Some("/b"), None));
    }

    #[test]
    fn truncated_or_garbage_input_never_panics() {
        let mut b = Vec::new();
        encode(&mut b, RENAME, 1, &[("/a/b", Some(F)), ("/c", Some(F))]);
        for n in 0..b.len() {
            assert_eq!(decode(&b[..n]).count(), 0);
        }
        let noise: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for n in 0..200 {
            decode(&noise[n..]).for_each(drop);
        }
    }

    #[test]
    fn hard_links() {
        let linked = Info { mode: 0o100644 | MODE_HLINK, ..F };
        assert!(linked.still_linked() && linked.is_file());
        assert!(!Info { mode: linked.mode | MODE_LAST_HLINK, ..F }.still_linked());
    }
}
