//! On-demand tmpfs inventory. Only metadata and cachestat, never read file contents.
//! The file view overlaps process mappings and is deliberately separate from RAM accounting.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use linux_raw_sys::general::{__NR_cachestat, cachestat, cachestat_range};
use rustix::fs::{self as rfs, AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags};

#[derive(Default, Debug, Clone, Copy)]
pub struct Sizes {
    pub allocated: u64,
    pub resident: u64,
    /// Blocks whose residency could not be determined.
    pub unknown: u64,
    pub files: u64,
    pub errors: u64,
    pub modified: u64,
}

impl Sizes {
    pub fn add(&mut self, other: &Self) {
        self.allocated += other.allocated;
        self.resident += other.resident;
        self.unknown += other.unknown;
        self.files += other.files;
        self.errors += other.errors;
        self.modified = self.modified.max(other.modified);
    }

    pub fn partial(&self) -> bool {
        self.unknown > 0 || self.errors > 0
    }
}

#[derive(Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub inode: u64,
    pub size: Sizes,
    /// Positive evidence only, from readable /proc entries.
    pub users: BTreeMap<u32, String>,
}

impl Entry {
    pub fn age(&self, at: u64) -> u64 {
        at.saturating_sub(self.size.modified)
    }

    /// A review filter, never permission to remove anything. Leave out incomplete,
    /// recently modified and currently referenced entries.
    pub fn review(&self, at: u64) -> bool {
        self.users.is_empty()
            && !self.size.partial()
            && self.size.modified > 0
            && self.age(at) >= 30 * 60
    }
}

#[derive(Default, Debug)]
pub struct Inventory {
    pub folder: PathBuf,
    pub entries: Vec<Entry>,
    pub total: Sizes,
    pub checked: usize,
    pub partial_processes: usize,
    pub at: u64,
    pub finished: Option<Instant>,
}

impl Inventory {
    pub fn review(&self, entry: &Entry) -> bool {
        self.checked > 0 && entry.review(self.at)
    }
}

// Keep the number of open parent descriptors and the stack bounded, including
// in a hostile or unusually deep directory in world-writable /tmp.
const MAX_DEPTH: usize = 96;
const SAFE: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY);

struct Walk {
    dev: u64,
    page: u64,
    hard_links: HashSet<u64>,
    no_cachestat: bool,
}

fn child(fd: BorrowedFd<'_>, name: &CStr, flags: OFlags) -> rustix::io::Result<OwnedFd> {
    // Single component from getdents, not a caller-supplied relative path.
    let resolve = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
    let flags = SAFE | flags;
    match rfs::openat2(fd, name, flags, Mode::empty(), resolve) {
        Err(rustix::io::Errno::NOSYS) => rfs::openat(fd, name, flags, Mode::empty()),
        other => other,
    }
}

/// Count pages already resident, without faulting swapped tmpfs pages back in.
/// Older kernels and unreadable files get an explicit unknown, never a fake 0.
fn cache_bytes(fd: &OwnedFd, page: u64) -> io::Result<u64> {
    let range = cachestat_range { off: 0, len: 0 };
    let mut stats = std::mem::MaybeUninit::<cachestat>::uninit();
    // SAFETY: the borrowed fd remains open, both pointers are valid and use
    // the Linux UAPI layouts. Only read the kernel output on success.
    unsafe {
        if libc::syscall(
            __NR_cachestat as libc::c_long,
            fd.as_raw_fd(),
            &range,
            stats.as_mut_ptr(),
            0u32,
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(stats.assume_init().nr_cache.saturating_mul(page))
    }
}

impl Walk {
    fn collect(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &CStr,
        stat: &rfs::Stat,
        depth: usize,
        size: &mut Sizes,
    ) {
        if stat.st_dev != self.dev || depth > MAX_DEPTH {
            size.errors += 1;
            return;
        }
        let kind = FileType::from_raw_mode(stat.st_mode);
        if !matches!(kind, FileType::RegularFile | FileType::Directory) {
            return;
        }
        size.modified = size.modified.max(stat.st_mtime.max(0) as u64);
        if kind == FileType::Directory {
            let Ok(mut dir) = child(parent, name, OFlags::DIRECTORY).and_then(Dir::new) else {
                size.errors += 1;
                return;
            };
            while let Some(item) = dir.next() {
                let Ok(item) = item else {
                    size.errors += 1;
                    continue;
                };
                let name = item.file_name();
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                let Ok(fd) = dir.fd() else {
                    size.errors += 1;
                    break;
                };
                match rfs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(st) => self.collect(fd, name, &st, depth + 1, size),
                    Err(_) => size.errors += 1,
                }
            }
            return;
        }
        if stat.st_nlink > 1 && !self.hard_links.insert(stat.st_ino) {
            return;
        }
        size.files += 1;
        let blocks = (stat.st_blocks.max(0) as u64).saturating_mul(512);
        size.allocated += blocks;
        if blocks == 0 {
            return;
        }
        if self.no_cachestat {
            size.unknown += blocks;
            return;
        }
        let result = child(parent, name, OFlags::empty())
            .map_err(io::Error::from)
            .and_then(|fd| cache_bytes(&fd, self.page));
        match result {
            Ok(bytes) => size.resident += bytes.min(blocks),
            Err(error) => {
                self.no_cachestat |= error.raw_os_error() == Some(libc::ENOSYS);
                size.unknown += blocks;
            }
        }
    }
}

fn open_folder(root: &Path, folder: &Path) -> io::Result<OwnedFd> {
    let relative = folder
        .strip_prefix(root)
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut fd = rfs::open(root, SAFE | OFlags::DIRECTORY, Mode::empty())?;
    if rfs::fstatfs(&fd)?.f_type as u64 != libc::TMPFS_MAGIC as u64 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dev = rfs::fstat(&fd)?.st_dev;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let name = std::ffi::CString::new(name.as_bytes())?;
        fd = child(fd.as_fd(), &name, OFlags::DIRECTORY)?;
        if rfs::fstat(&fd)?.st_dev != dev {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(fd)
}

pub fn scan(root: &Path, folder: &Path) -> io::Result<Inventory> {
    let fd = open_folder(root, folder)?;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page <= 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut walk = Walk {
        dev: rfs::fstat(&fd)?.st_dev,
        page: page as u64,
        hard_links: HashSet::new(),
        no_cachestat: false,
    };
    let mut inv = Inventory {
        folder: folder.into(),
        ..Default::default()
    };
    let mut dir = Dir::new(fd)?;
    // Deterministic attribution of hard links shared across top-level entries.
    let mut names = Vec::new();
    for item in &mut dir {
        let item = item?;
        let name = item.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    for name in names {
        let fd = dir.fd()?;
        let Ok(st) = rfs::statat(fd, &name, AtFlags::SYMLINK_NOFOLLOW) else {
            inv.total.errors += 1;
            continue;
        };
        let kind = FileType::from_raw_mode(st.st_mode);
        let mut size = Sizes::default();
        walk.collect(fd, &name, &st, 0, &mut size);
        inv.total.add(&size);
        if size.allocated == 0 && size.errors == 0 {
            continue;
        }
        inv.entries.push(Entry {
            path: folder.join(OsStr::from_bytes(name.to_bytes())),
            is_dir: kind == FileType::Directory,
            inode: st.st_ino,
            size,
            users: BTreeMap::new(),
        });
    }
    inv.entries
        .sort_by_key(|e| std::cmp::Reverse((e.size.resident, e.size.allocated)));
    attach_users(&mut inv, Path::new("/proc"));
    inv.at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    inv.finished = Some(Instant::now());
    Ok(inv)
}

fn mapped_paths(maps: &[u8]) -> impl Iterator<Item = &Path> {
    maps.split(|b| *b == b'\n').filter_map(|line| {
        let start = line.iter().position(|b| *b == b'/')?;
        Some(Path::new(OsStr::from_bytes(&line[start..])))
    })
}

fn attach_users(inv: &mut Inventory, proc_root: &Path) {
    let index: HashMap<OsString, usize> = inv
        .entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| Some((e.path.file_name()?.to_owned(), i)))
        .collect();
    let Ok(dirs) = fs::read_dir(proc_root) else {
        inv.partial_processes += 1;
        return;
    };
    for dir in dirs.flatten() {
        let Ok(pid) = dir.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let p = dir.path();
        let mut hits = HashSet::new();
        let mut record = |path: &Path| {
            if let Some(Component::Normal(name)) = path
                .strip_prefix(&inv.folder)
                .ok()
                .and_then(|s| s.components().next())
            {
                if let Some(&idx) = index.get(name) {
                    hits.insert(idx);
                }
            }
        };
        for link in ["cwd", "exe"] {
            if let Ok(path) = fs::read_link(p.join(link)) {
                record(&path);
            }
        }
        let mut partial = false;
        if let Ok(entries) = fs::read_dir(p.join("fd")) {
            for item in entries.flatten() {
                if let Ok(path) = fs::read_link(item.path()) {
                    record(&path);
                }
            }
        } else {
            partial = true;
        }
        if let Ok(maps) = fs::read(p.join("maps")) {
            for path in mapped_paths(&maps) {
                record(path);
            }
        } else {
            partial = true;
        }
        if partial {
            inv.partial_processes += 1;
        } else {
            inv.checked += 1;
        }
        if !hits.is_empty() {
            let name = fs::read_to_string(p.join("comm")).unwrap_or_default();
            for i in hits {
                inv.entries[i].users.insert(pid, name.trim().to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Option<Self> {
            let root = Path::new("/dev/shm");
            if !root.is_dir() {
                return None;
            }
            let path = root.join(format!(
                "ramdog-inventory-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Some(Self(path))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inventory_counts_blocks_once_and_never_follows_links() {
        let Some(temp) = Temp::new() else { return };
        let root = &temp.0;
        let folder = root.join("dir with spaces");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("pages");
        fs::write(&file, vec![23; 32768]).unwrap();
        fs::hard_link(&file, root.join("second-name")).unwrap();
        fs::File::create(root.join("sparse"))
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
        symlink(root, folder.join("cycle")).unwrap();
        symlink("/etc", root.join("elsewhere")).unwrap();

        let inv = scan(root, root).unwrap();
        assert_eq!(inv.total.files, 2);
        let bytes = file.metadata().unwrap().blocks() * 512;
        assert_eq!(inv.total.allocated, bytes);
        assert_eq!(inv.total.errors, 0);
        assert!(inv.total.resident <= bytes);
        if inv.total.unknown == 0 {
            assert_eq!(inv.total.resident, bytes);
        }
        assert_eq!(inv.entries.len(), 1);
        assert_eq!(inv.entries[0].path, folder);
        assert!(inv.entries[0].is_dir);
        assert_eq!(scan(root, &folder).unwrap().entries[0].path, file);
        assert!(open_folder(root, &folder.join("cycle")).is_err());
        assert!(open_folder(root, &root.join("elsewhere")).is_err());
        assert!(open_folder(root, &root.join("..")).is_err());
        assert!(open_folder(root, Path::new("/")).is_err());
    }

    #[test]
    fn activity_requires_a_path_component_match_and_handles_mapped_files() {
        let Some(temp) = Temp::new() else { return };
        let root = &temp.0;
        let p = root.join("456");
        fs::create_dir_all(p.join("fd")).unwrap();
        fs::write(p.join("comm"), "postgres\n").unwrap();
        symlink("/tmp/work/db", p.join("cwd")).unwrap();
        symlink("/tmp/work/db/a", p.join("fd/3")).unwrap();
        symlink("/tmp/other", p.join("fd/4")).unwrap();
        fs::write(
            p.join("maps"),
            "0040 rw-p 000 00:00 0    /tmp/mapped file\n",
        )
        .unwrap();
        let mut inv = Inventory {
            folder: "/tmp".into(),
            entries: ["work", "wor", "other", "mapped file"]
                .map(|name| Entry {
                    path: Path::new("/tmp").join(name),
                    inode: 1,
                    size: Sizes {
                        modified: 100,
                        ..Default::default()
                    },
                    is_dir: name != "mapped file",
                    users: BTreeMap::new(),
                })
                .into(),
            ..Default::default()
        };
        attach_users(&mut inv, root);
        assert_eq!(inv.checked, 1);
        for idx in [0, 2, 3] {
            assert_eq!(inv.entries[idx].users.len(), 1);
            assert_eq!(inv.entries[idx].users[&456], "postgres");
            assert!(!inv.entries[idx].review(3600));
        }
        let quiet = &mut inv.entries[1];
        assert!(quiet.users.is_empty());
        assert!(!quiet.review(120));
        assert!(quiet.review(3600));
        quiet.size.errors += 1;
        assert!(!quiet.review(3600));
        quiet.size.errors = 0;
        quiet.size.unknown = 4096;
        assert!(!quiet.review(3600));
        quiet.size.unknown = 0;
        inv.at = 3600;
        assert!(inv.review(&inv.entries[1]));
        inv.checked = 0;
        assert!(!inv.review(&inv.entries[1]));
    }
}
