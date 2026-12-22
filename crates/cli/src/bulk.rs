//! Decoder for `getattrlistbulk(2)` buffers, which return the metadata of a
//! whole directory in a few calls instead of one `lstat` per file.

pub const CMN_NAME: u32 = 0x0000_0001;
pub const CMN_DEVID: u32 = 0x0000_0002;
pub const CMN_OBJTYPE: u32 = 0x0000_0008;
pub const CMN_FILEID: u32 = 0x0200_0000;
pub const CMN_ERROR: u32 = 0x2000_0000;
pub const CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
pub const FILE_DATAALLOCSIZE: u32 = 0x0000_0400;

pub const COMMON: u32 = CMN_RETURNED_ATTRS | CMN_ERROR | CMN_NAME | CMN_DEVID | CMN_OBJTYPE | CMN_FILEID;

const VREG: u32 = 1;
const VDIR: u32 = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Other,
}

#[derive(Debug)]
pub struct Entry<'a> {
    pub name: &'a [u8],
    pub dev: i32,
    pub ino: u64,
    pub kind: Kind,
    pub bytes: u64,
}

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}
impl<'a> Cursor<'a> {
    fn get<const N: usize>(&mut self) -> Option<[u8; N]> {
        let v = self.data.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(v)
    }
    fn u32(&mut self) -> Option<u32> {
        self.get().map(u32::from_ne_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.get().map(u64::from_ne_bytes)
    }
}

/// Decodes one entry. Attributes are packed in bit order, except that the
/// returned set comes first and the per-entry error second.
fn entry(data: &[u8]) -> Option<Entry<'_>> {
    let mut c = Cursor { data, at: 4 };
    let common = c.u32()?;
    let _vol = c.u32()?;
    let _dir = c.u32()?;
    let file = c.u32()?;
    let _fork = c.u32()?;
    if common & CMN_ERROR != 0 && c.u32()? != 0 {
        return None;
    }
    let mut name: &[u8] = &[];
    if common & CMN_NAME != 0 {
        let base = c.at;
        let off = c.u32()? as i32;
        let len = c.u32()? as usize;
        let start = usize::try_from(base as i64 + off as i64).ok()?;
        name = data.get(start..start.checked_add(len)?)?;
        name = name.strip_suffix(&[0]).unwrap_or(name);
    }
    let dev = if common & CMN_DEVID != 0 { c.u32()? as i32 } else { return None };
    let kind = match if common & CMN_OBJTYPE != 0 { c.u32()? } else { 0 } {
        VREG => Kind::File,
        VDIR => Kind::Dir,
        _ => Kind::Other,
    };
    let ino = if common & CMN_FILEID != 0 { c.u64()? } else { return None };
    let bytes = if file & FILE_DATAALLOCSIZE != 0 { c.u64()? } else { 0 };
    Some(Entry { name, dev, ino, kind, bytes })
}

pub fn decode(mut buf: &[u8], count: usize, mut each: impl FnMut(Entry)) {
    for _ in 0..count {
        let Some(len) = buf.first_chunk::<4>().map(|b| u32::from_ne_bytes(*b) as usize) else { return };
        if len < 4 || len > buf.len() {
            return;
        }
        if let Some(e) = entry(&buf[..len]) {
            each(e);
        }
        buf = &buf[len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(out: &mut Vec<u8>, name: &str, kind: u32, ino: u64, bytes: Option<u64>) {
        let mut b: Vec<u8> = vec![];
        let file = if bytes.is_some() { FILE_DATAALLOCSIZE } else { 0 };
        for v in [0, COMMON, 0, 0, file, 0, 0] {
            b.extend(v.to_ne_bytes()); // length placeholder, returned set, error
        }
        let fixed = 8 + 4 + 4 + 8 + if bytes.is_some() { 8 } else { 0 };
        b.extend((fixed as u32).to_ne_bytes());
        b.extend((name.len() as u32 + 1).to_ne_bytes());
        b.extend(7u32.to_ne_bytes());
        b.extend(kind.to_ne_bytes());
        b.extend(ino.to_ne_bytes());
        if let Some(n) = bytes {
            b.extend(n.to_ne_bytes());
        }
        b.extend(name.as_bytes());
        b.push(0);
        b.resize(b.len().next_multiple_of(8), 0);
        let len = b.len() as u32;
        b[..4].copy_from_slice(&len.to_ne_bytes());
        out.extend(b);
    }

    #[test]
    fn decodes_files_and_folders() {
        let mut b = vec![];
        push(&mut b, "report.pdf", VREG, 99, Some(8192));
        push(&mut b, "src", VDIR, 100, None);
        let mut got = vec![];
        decode(&b, 2, |e| got.push((String::from_utf8(e.name.to_vec()).unwrap(), e.dev, e.ino, e.kind, e.bytes)));
        assert_eq!(got[0], ("report.pdf".into(), 7, 99, Kind::File, 8192));
        assert_eq!(got[1], ("src".into(), 7, 100, Kind::Dir, 0));
        for n in 0..b.len() {
            decode(&b[..n], 2, |_| {});
        }
    }
}
