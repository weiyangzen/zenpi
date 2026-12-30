//! Single audited OS VM & allocator-trim boundary (`<= 240 LOC`).
//!
//! Strict Non-Shrinking WORM Inode Law: published `.slab` inodes are never
//! shrunk; readers verify `O_NOFOLLOW`, `S_IFREG`, `st_size >= len`, call
//! `mmap(PROT_READ | MAP_SHARED)`, and immediately `close(fd)` (`0` reader FDs,
//! `0` reader `flock`, `0` permanent sealing on dynamic VMAs).

use std::{
    fs::File,
    io,
    path::Path,
    ptr::NonNull,
    sync::{Arc, OnceLock},
};

/// Runtime OS VM page size (`4096`, `16384`, or `65536`).
pub fn page_size() -> usize {
    static PAGE_SIZE: OnceLock<usize> = OnceLock::new();
    *PAGE_SIZE.get_or_init(|| {
        #[cfg(unix)]
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a pure read-only POSIX query.
        match unsafe { libc::sysconf(libc::_SC_PAGESIZE) } {
            n if n > 0 => n as usize,
            _ => 4096,
        }
        #[cfg(not(unix))]
        4096
    })
}

/// Base-2 log of runtime OS page size (`12` for 4K, `14` for 16K).
pub fn page_align_log2() -> u32 {
    page_size().trailing_zeros()
}

/// Immutable `Arc`-shared `PROT_READ | MAP_SHARED` segment with zero held FDs.
#[derive(Debug)]
pub struct MmapSegment {
    ptr: NonNull<u8>,
    mapped_len: usize,
    logical_len: usize,
}

// SAFETY: Strictly `PROT_READ | MAP_SHARED` over a non-shrinking WORM inode;
// no mutable slice is ever exposed and `munmap` runs once in `Drop`.
unsafe impl Send for MmapSegment {}
unsafe impl Sync for MmapSegment {}

impl MmapSegment {
    /// Map `path` read-only (`O_NOFOLLOW`, `S_IFREG`, `st_size >= min_len`) and
    /// immediately `close(fd)`.
    #[cfg(unix)]
    pub fn map_readonly(path: &Path, min_len: Option<usize>) -> io::Result<Arc<Self>> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in slab path"))?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: Valid NUL-terminated path; fd is closed unconditionally by `FdGuard`.
        let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        struct FdGuard(libc::c_int);
        impl Drop for FdGuard {
            fn drop(&mut self) {
                // SAFETY: Exclusively owned open fd.
                unsafe { libc::close(self.0) };
            }
        }
        let _guard = FdGuard(fd);
        // SAFETY: `st` is POD populated by `fstat` on a valid open fd.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not regular file",
            ));
        }
        let len = usize::try_from(st.st_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid slab size"))?;
        if min_len.is_some_and(|req| len < req) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "slab too short",
            ));
        }
        if len == 0 {
            let empty = Self {
                ptr: NonNull::dangling(),
                mapped_len: 0,
                logical_len: 0,
            };
            return Ok(Arc::new(empty));
        }
        // SAFETY: Valid regular-file fd with `len > 0`; strictly `PROT_READ | MAP_SHARED`.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(addr.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned null"))?;
        let seg = Self {
            ptr,
            mapped_len: len,
            logical_len: len,
        };
        Ok(Arc::new(seg))
    }

    #[cfg(not(unix))]
    pub fn map_readonly(_path: &Path, _min_len: Option<usize>) -> io::Result<Arc<Self>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unix required"))
    }

    pub const fn len(&self) -> usize {
        self.logical_len
    }

    pub const fn is_empty(&self) -> bool {
        self.logical_len == 0
    }

    pub fn as_ptr_addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// Borrow immutable `PROT_READ` bytes `[0..logical_len)`.
    pub fn as_bytes(&self) -> &[u8] {
        if self.logical_len == 0 {
            return &[];
        }
        // SAFETY: Live `PROT_READ` mapping over non-shrinking WORM inode for `&self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.logical_len) }
    }

    /// Reclaim clean page-cache pages for a hibernated page.
    pub fn advise_cold(&self) {
        #[cfg(unix)]
        if self.mapped_len > 0 {
            #[cfg(target_os = "macos")]
            let adv = libc::MADV_FREE_REUSABLE;
            #[cfg(not(target_os = "macos"))]
            let adv = libc::MADV_DONTNEED;
            // SAFETY: Owned live mapping `[ptr, ptr + mapped_len)`.
            unsafe { libc::madvise(self.ptr.as_ptr().cast(), self.mapped_len, adv) };
        }
    }

    /// Re-activate clean pages on wake (`MADV_FREE_REUSE` on macOS + `MADV_WILLNEED`).
    pub fn advise_willneed(&self) {
        #[cfg(unix)]
        if self.mapped_len > 0 {
            let p = self.ptr.as_ptr().cast();
            // SAFETY: Owned live mapping `[ptr, ptr + mapped_len)`.
            unsafe {
                #[cfg(target_os = "macos")]
                libc::madvise(p, self.mapped_len, libc::MADV_FREE_REUSE);
                libc::madvise(p, self.mapped_len, libc::MADV_WILLNEED);
            }
        }
    }
}

impl Drop for MmapSegment {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.mapped_len > 0 {
            // SAFETY: `(ptr, mapped_len)` returned by `libc::mmap`, unmapped once.
            unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.mapped_len) };
        }
    }
}

/// Best-effort append preallocation (`fallocate` Linux / `F_PREALLOCATE` macOS).
pub fn preallocate_append(file: &File, additional_bytes: u64) -> io::Result<()> {
    if additional_bytes == 0 {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let mut st = libc::fstore_t {
            fst_flags: libc::F_ALLOCATECONTIG,
            fst_posmode: libc::F_PEOFPOSMODE,
            fst_offset: 0,
            fst_length: i64::try_from(additional_bytes).unwrap_or(i64::MAX),
            fst_bytesalloc: 0,
        };
        // SAFETY: Valid fd and initialized `fstore_t` (`F_PEOFPOSMODE`, `fst_offset = 0`).
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut st) } == -1 {
            st.fst_flags = libc::F_ALLOCATEALL;
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut st) };
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let off = i64::try_from(file.metadata()?.len()).unwrap_or(0);
        let len = i64::try_from(additional_bytes).unwrap_or(i64::MAX);
        // SAFETY: `FALLOC_FL_KEEP_SIZE` reserves blocks without altering `st_size`.
        unsafe { libc::fallocate(file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, off, len) };
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = file;
    Ok(())
}

/// Post-turn allocator pressure relief (`malloc_trim` / `malloc_zone_pressure_relief`).
pub fn trim_allocator_heaps() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
        }
        // SAFETY: NULL zone relieves pressure across default Darwin malloc zones.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> libc::c_int;
        }
        // SAFETY: Thread-safe glibc arena page release.
        unsafe { malloc_trim(0) };
    }
}
