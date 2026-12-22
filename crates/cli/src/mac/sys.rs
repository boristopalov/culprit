//! The macOS interfaces the recorder needs. Struct layouts and constants come
//! from xnu's public headers (proc_info.h, resource.h, fsevents.h, attr.h).

use crate::bulk;
use culprit_core::tracker::Fs;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    io,
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

pub const DATA_VOLUME: &str = "/System/Volumes/Data";
pub const VM_VOLUME: &str = "/System/Volumes/VM";

fn check(r: c_int) -> io::Result<c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

// ---- processes ----

pub fn pids(buf: &mut Vec<i32>) {
    buf.resize(buf.capacity().max(4096), 0);
    // SAFETY: the size passed is the size of the buffer.
    let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), (buf.len() * 4) as c_int) };
    buf.truncate(n.max(0) as usize);
    if n as usize == buf.capacity() {
        buf.reserve(buf.len() * 2); // Full: there may be more next time.
    }
}

pub struct Usage {
    /// Identifies this process even if its pid is reused later.
    pub started: u64,
    /// Bytes this process has caused to be written to storage since it started.
    pub written: u64,
}

pub fn usage(pid: i32) -> Option<Usage> {
    // SAFETY: flavor V4 fills exactly a rusage_info_v4.
    unsafe {
        let mut ru: libc::rusage_info_v4 = zeroed();
        let r = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut ru).cast());
        (r == 0).then_some(Usage { started: ru.ri_proc_start_abstime, written: ru.ri_diskio_byteswritten })
    }
}

pub fn uptime_ticks() -> u64 {
    unsafe extern "C" {
        safe fn mach_absolute_time() -> u64;
    }
    mach_absolute_time()
}

pub fn exe_path(pid: i32) -> String {
    let mut b = [0u8; 4096];
    // SAFETY: the kernel writes at most b.len() bytes and returns the count.
    let n = unsafe { libc::proc_pidpath(pid, b.as_mut_ptr().cast(), b.len() as u32) };
    String::from_utf8_lossy(&b[..n.clamp(0, 4096) as usize]).into_owned()
}

pub fn comm(pid: i32) -> String {
    if pid == 0 {
        return "kernel_task".into();
    }
    let mut b = [0u8; 256];
    // SAFETY: as above.
    let n = unsafe { libc::proc_name(pid, b.as_mut_ptr().cast(), b.len() as u32) };
    String::from_utf8_lossy(&b[..n.clamp(0, 256) as usize]).into_owned()
}

// ---- open files ----

const PROC_PIDLISTFDS: c_int = 1;
const PROC_PIDFDVNODEPATHINFO: c_int = 2;
const PROX_FDTYPE_VNODE: u32 = 1;
const FWRITE: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct FdInfo {
    fd: i32,
    kind: u32,
}

#[repr(C)]
struct VnodeFdInfoWithPath {
    // proc_fileinfo
    openflags: u32,
    status: u32,
    offset: i64,
    ftype: i32,
    guardflags: u32,
    // vinfo_stat
    dev: u32,
    mode: u16,
    nlink: u16,
    ino: u64,
    uid: u32,
    gid: u32,
    times: [i64; 8],
    size: i64,
    blocks: i64,
    blksize: i32,
    flags: u32,
    gen_: u32,
    rdev: u32,
    spare: [i64; 2],
    // rest of vnode_info
    vtype: i32,
    pad: i32,
    fsid: [i32; 2],
    path: [u8; 1024],
}
const _: () = assert!(size_of::<VnodeFdInfoWithPath>() == 24 + 136 + 16 + 1024);

unsafe extern "C" {
    fn proc_pidfdinfo(pid: c_int, fd: c_int, flavor: c_int, buf: *mut c_void, size: c_int) -> c_int;
}

/// Calls `each(dev, ino, path, allocated bytes)` for files a process can write to.
pub fn writable_files(pid: i32, mut each: impl FnMut(i32, u64, &str, u64)) {
    let mut fds = vec![FdInfo { fd: 0, kind: 0 }; 1024];
    let cap = (fds.len() * size_of::<FdInfo>()) as c_int;
    // SAFETY: the size passed is the size of the buffer.
    let n = unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), cap) };
    fds.truncate(n.max(0) as usize / size_of::<FdInfo>());
    for f in fds.iter().filter(|f| f.kind == PROX_FDTYPE_VNODE) {
        // SAFETY: plain old data, valid when zeroed; size matches the struct.
        let mut v: VnodeFdInfoWithPath = unsafe { zeroed() };
        let size = size_of::<VnodeFdInfoWithPath>() as c_int;
        let n = unsafe { proc_pidfdinfo(pid, f.fd, PROC_PIDFDVNODEPATHINFO, (&raw mut v).cast(), size) };
        if n != size || v.openflags & FWRITE == 0 || v.mode & 0o170000 != 0o100000 || v.nlink == 0 {
            continue;
        }
        let len = v.path.iter().position(|b| *b == 0).unwrap_or(v.path.len());
        if let Ok(p) = std::str::from_utf8(&v.path[..len])
            && p.starts_with('/')
        {
            each(v.dev as i32, v.ino, p, v.blocks.max(0) as u64 * 512);
        }
    }
}

// ---- file events ----

#[repr(C)]
struct CloneArgs {
    event_list: *mut i8,
    num_events: i32,
    queue_depth: i32,
    fd: *mut i32,
}
const FSEVENTS_CLONE: libc::c_ulong = 0x8018_7301; // _IOW('s', 1, 24 bytes)
const FSEVENTS_WANT_COMPACT_EVENTS: libc::c_ulong = 0x2000_7365; // _IO('s', 101)

pub fn open_events() -> io::Result<File> {
    use culprit_core::fsevents as fse;
    let dev = File::open("/dev/fsevents")?;
    let mut wanted = [0i8; 16];
    for k in [fse::CREATE_FILE, fse::DELETE, fse::RENAME, fse::CONTENT_MODIFIED, fse::CLONE] {
        wanted[k as usize] = 1;
    }
    let mut fd = -1;
    let mut args = CloneArgs {
        event_list: wanted.as_mut_ptr(),
        num_events: wanted.len() as i32,
        queue_depth: 65536,
        fd: &mut fd,
    };
    // SAFETY: args matches fsevent_clone_args, and on success fd is ours to own.
    unsafe {
        check(libc::ioctl(dev.as_raw_fd(), FSEVENTS_CLONE, &mut args))?;
        let stream = File::from_raw_fd(fd);
        check(libc::ioctl(stream.as_raw_fd(), FSEVENTS_WANT_COMPACT_EVENTS, 0))?;
        Ok(stream)
    }
}

pub fn readable_within(f: &File, ms: i32) -> bool {
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut p, 1, ms) > 0 }
}

// ---- file system ----

pub struct Disk;

impl Fs for Disk {
    fn stat(&self, path: &str) -> Option<(u64, u64)> {
        let m = std::fs::symlink_metadata(path).ok()?;
        Some((m.ino(), m.blocks() * 512))
    }
    fn tree_size(&self, path: &str) -> Option<u64> {
        let (mut sum, mut seen) = (0, 0u32);
        walk(Path::new(path), |_, bytes| {
            sum += bytes;
            seen += 1;
            seen < 200_000
        })
        .ok()?;
        (seen < 200_000).then_some(sum)
    }
}

#[repr(C)]
struct AttrList {
    count: u16,
    reserved: u16,
    common: u32,
    vol: u32,
    dir: u32,
    file: u32,
    fork: u32,
}

unsafe extern "C" {
    fn getattrlistbulk(fd: c_int, list: *mut AttrList, buf: *mut c_void, size: usize, options: u64) -> c_int;
}

/// Visits every regular file below `root` on the same volume as (inode, bytes)
/// until `each` returns false. Returns how many folders could not be read.
pub fn walk(root: &Path, mut each: impl FnMut(u64, u64) -> bool) -> io::Result<u64> {
    let dev = std::fs::symlink_metadata(root)?.dev() as i32;
    let mut stack = vec![root.as_os_str().as_bytes().to_vec()];
    // u64s keep the buffer aligned the way the kernel lays out entries.
    let mut buf = vec![0u64; 32 * 1024];
    let mut unreadable = 0;
    let mut go = true;
    while let Some(dir) = stack.pop() {
        let Ok(c) = CString::new(dir.as_slice()) else { continue };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: c is a valid C string; a non-negative result is a new descriptor.
        let fd = unsafe {
            match libc::open(c.as_ptr(), flags) {
                ..0 => {
                    unreadable += 1;
                    continue;
                }
                fd => OwnedFd::from_raw_fd(fd),
            }
        };
        loop {
            let mut list = AttrList {
                count: 5, // ATTR_BIT_MAP_COUNT
                reserved: 0,
                common: bulk::COMMON,
                vol: 0,
                dir: 0,
                file: bulk::FILE_DATAALLOCSIZE,
                fork: 0,
            };
            let size = buf.len() * 8;
            // SAFETY: list and buf outlive the call and size is buf's size in bytes.
            let n = unsafe { getattrlistbulk(fd.as_raw_fd(), &mut list, buf.as_mut_ptr().cast(), size, 0) };
            if n <= 0 {
                unreadable += (n < 0) as u64;
                break;
            }
            // SAFETY: viewing initialised u64s as bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size) };
            bulk::decode(bytes, n as usize, |e| match e.kind {
                bulk::Kind::File if e.dev == dev => go &= each(e.ino, e.bytes),
                // Mount points report the volume they cover or the one mounted
                // there; opening re-checks nothing, so compare here.
                bulk::Kind::Dir if e.dev == dev => {
                    let mut p = dir.clone();
                    if p.last() != Some(&b'/') {
                        p.push(b'/');
                    }
                    p.extend(e.name);
                    stack.push(p);
                }
                _ => {}
            });
            if !go {
                return Ok(unreadable);
            }
        }
    }
    Ok(unreadable)
}

pub fn device_of(path: &str) -> io::Result<i32> {
    Ok(std::fs::metadata(path)?.dev() as i32)
}

/// (free, total) bytes of the volume holding a path.
pub fn space(path: &str) -> io::Result<(u64, u64)> {
    let c = CString::new(path)?;
    // SAFETY: statfs fills the struct on success.
    unsafe {
        let mut s: libc::statfs = zeroed();
        check(libc::statfs(c.as_ptr(), &mut s))?;
        Ok((s.f_bavail * s.f_bsize as u64, s.f_blocks * s.f_bsize as u64))
    }
}

/// Swap lives on its own volume but shares free space with everything else.
pub fn swap_bytes() -> u64 {
    std::fs::read_dir(VM_VOLUME)
        .map(|d| d.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.blocks() * 512).sum())
        .unwrap_or(0)
}

/// Makes this thread's disk access yield to everything else.
pub fn throttle_this_thread() {
    unsafe extern "C" {
        fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
    }
    // SAFETY: IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE.
    unsafe { setiopolicy_np(0, 1, 3) };
}

// ---- disk counters ----

type Cf = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(v: Cf);
    fn CFStringCreateWithCString(alloc: Cf, s: *const c_char, encoding: u32) -> Cf;
    fn CFDictionaryGetValue(d: Cf, key: Cf) -> Cf;
    fn CFNumberGetValue(n: Cf, kind: isize, out: *mut c_void) -> u8;
    fn CFEqual(a: Cf, b: Cf) -> u8;
    fn CFGetTypeID(v: Cf) -> usize;
    fn CFDictionaryGetTypeID() -> usize;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut c_void, iter: *mut u32) -> c_int;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> c_int;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: Cf, alloc: Cf, options: u32) -> Cf;
    fn IORegistryEntrySearchCFProperty(entry: u32, plane: *const c_char, key: Cf, alloc: Cf, options: u32) -> Cf;
}

struct Owned(Cf);
impl Owned {
    fn string(s: &CStr) -> Self {
        // SAFETY: valid C string; kCFStringEncodingUTF8.
        Self(unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), 0x0800_0100) })
    }
    fn dictionary(self) -> Option<Self> {
        // SAFETY: self.0 is a live CF object when not null.
        (!self.0.is_null() && unsafe { CFGetTypeID(self.0) == CFDictionaryGetTypeID() }).then_some(self)
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we hold one reference.
            unsafe { CFRelease(self.0) }
        }
    }
}

/// Bytes written to internal disks since boot, whoever wrote them.
pub fn device_bytes_written() -> Option<u64> {
    let (stats, written) = (Owned::string(c"Statistics"), Owned::string(c"Bytes (Write)"));
    let (proto, place) = (Owned::string(c"Protocol Characteristics"), Owned::string(c"Physical Interconnect Location"));
    let internal = Owned::string(c"Internal");
    let mut sum = None;
    // SAFETY: all keys are live CFStrings, returned properties are owned by us,
    // and values borrowed from a dictionary are used before it is released.
    unsafe {
        let mut iter = 0;
        if IOServiceGetMatchingServices(0, IOServiceMatching(c"IOBlockStorageDriver".as_ptr()), &mut iter) != 0 {
            return None;
        }
        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }
            // kIORegistryIterateRecursively | kIORegistryIterateParents
            let p = IORegistryEntrySearchCFProperty(entry, c"IOService".as_ptr(), proto.0, std::ptr::null(), 3);
            let is_internal = Owned(p).dictionary().is_some_and(|p| {
                let v = CFDictionaryGetValue(p.0, place.0);
                !v.is_null() && CFEqual(v, internal.0) != 0
            });
            if is_internal
                && let Some(s) = Owned(IORegistryEntryCreateCFProperty(entry, stats.0, std::ptr::null(), 0)).dictionary()
            {
                let n = CFDictionaryGetValue(s.0, written.0);
                let mut v = 0i64;
                if !n.is_null() && CFNumberGetValue(n, 4, (&raw mut v).cast()) != 0 {
                    *sum.get_or_insert(0) += v as u64;
                }
            }
            IOObjectRelease(entry);
        }
        IOObjectRelease(iter);
    }
    sum
}
