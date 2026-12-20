//! Thin, safe wrappers over the `*at` family of syscalls.
//!
//! Every operation is relative to an already-open directory descriptor and takes a single
//! path component, so a symlink swapped into a parent cannot redirect it.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryStat {
    pub kind: Kind,
    pub size: u64,
}

pub(crate) fn cstring(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

fn owned(rc: libc::c_int) -> io::Result<OwnedFd> {
    let fd = check(rc)?;
    // SAFETY: `fd` was just returned by a successful open and is owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) fn open_root(path: &Path) -> io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `c` is a valid NUL-terminated string for the duration of the call.
    owned(unsafe { libc::open(c.as_ptr(), DIR_FLAGS) })
}

/// `lstat` of one entry: never follows a symlink.
pub(crate) fn stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<EntryStat> {
    // SAFETY: an all-zero `stat` is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid fd, NUL-terminated name and writable `st`.
    check(unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => Kind::Dir,
        libc::S_IFREG => Kind::File,
        libc::S_IFLNK => Kind::Symlink,
        _ => Kind::Other,
    };
    Ok(EntryStat {
        kind,
        size: u64::try_from(st.st_size).unwrap_or(0),
    })
}

/// `lstat` kind of one entry: never follows a symlink.
pub(crate) fn kind_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Kind> {
    stat_at(dir, name).map(|s| s.kind)
}

pub(crate) fn open_dir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: valid fd and NUL-terminated name.
    owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), DIR_FLAGS) })
}

pub(crate) fn mkdir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    // SAFETY: valid fd and NUL-terminated name.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) })?;
    Ok(())
}

/// Opens for reading. `O_NONBLOCK` keeps a planted FIFO from hanging the caller.
pub(crate) fn open_read_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: valid fd and NUL-terminated name.
    owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(File::from)
}

pub(crate) fn create_new_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<File> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let mode: libc::c_uint = 0o600;
    // SAFETY: valid fd, NUL-terminated name, and the mode `O_CREAT` requires.
    owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) }).map(File::from)
}

pub(crate) fn rename_at(dir: BorrowedFd<'_>, from: &CStr, to: &CStr) -> io::Result<()> {
    rename_between(dir, from, dir, to)
}

pub(crate) fn rename_between(
    from_dir: BorrowedFd<'_>,
    from: &CStr,
    to_dir: BorrowedFd<'_>,
    to: &CStr,
) -> io::Result<()> {
    // SAFETY: valid fds and NUL-terminated names.
    check(unsafe {
        libc::renameat(
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
        )
    })?;
    Ok(())
}

pub(crate) fn unlink_at(dir: BorrowedFd<'_>, name: &CStr, is_dir: bool) -> io::Result<()> {
    let flags = if is_dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: valid fd and NUL-terminated name.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })?;
    Ok(())
}

fn clear_errno() {
    #[cfg(target_os = "macos")]
    // SAFETY: `__error` returns this thread's errno slot.
    unsafe {
        *libc::__error() = 0;
    }
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns this thread's errno slot.
    unsafe {
        *libc::__errno_location() = 0;
    }
}

/// Entry names of an open directory, without `.` and `..`.
pub(crate) fn read_dir(dir: BorrowedFd<'_>) -> io::Result<Vec<CString>> {
    // A fresh open (not `dup`) so the read offset is not shared with the caller's fd.
    let fd = open_dir_at(dir, c".")?;
    let raw = std::os::fd::IntoRawFd::into_raw_fd(fd);
    // SAFETY: `raw` is an owned directory fd; on success the stream takes ownership of it.
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `raw` is still ours to close.
        unsafe { libc::close(raw) };
        return Err(err);
    }

    let mut names = Vec::new();
    let result = loop {
        clear_errno();
        // SAFETY: `stream` is a live DIR* used only by this thread.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let err = io::Error::last_os_error();
            break match err.raw_os_error() {
                Some(0) | None => Ok(()),
                _ => Err(err),
            };
        }
        // SAFETY: `d_name` is NUL-terminated and valid until the next `readdir`.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name != c"." && name != c".." {
            names.push(name.to_owned());
        }
    };
    // SAFETY: `stream` is live and not used after this call.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

/// Bytes available to unprivileged writers on the filesystem holding `dir`.
#[allow(clippy::unnecessary_cast)] // field widths differ between macOS and Linux
pub(crate) fn free_bytes(dir: BorrowedFd<'_>) -> io::Result<u64> {
    // SAFETY: an all-zero `statvfs` is a valid out-parameter.
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid fd and writable `vfs`.
    check(unsafe { libc::fstatvfs(dir.as_raw_fd(), &mut vfs) })?;
    Ok((vfs.f_bavail as u64).saturating_mul(vfs.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::os::unix::fs::symlink;

    #[test]
    fn nofollow_rejects_symlinks_directly_at_syscall_layer() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real_dir = tmp.path().join("real-dir");
        std::fs::create_dir(&real_dir).expect("mkdir");
        let real_file = tmp.path().join("real-file.txt");
        std::fs::write(&real_file, b"secret").expect("write");

        let dir_link = tmp.path().join("dir-link");
        let file_link = tmp.path().join("file-link");
        symlink(&real_dir, &dir_link).expect("symlink dir");
        symlink(&real_file, &file_link).expect("symlink file");

        // `open_root` uses `DIR_FLAGS` (O_DIRECTORY | O_NOFOLLOW); macOS returns ENOTDIR, Linux ELOOP.
        let root_err = open_root(&dir_link).expect_err("open_root must reject symlink");
        assert!(matches!(
            root_err.raw_os_error(),
            Some(libc::ELOOP | libc::ENOTDIR)
        ));

        let root_fd = open_root(tmp.path()).expect("open root");

        // `open_dir_at` uses `DIR_FLAGS` (O_DIRECTORY | O_NOFOLLOW) and must reject a symlink to a dir.
        let dir_err = open_dir_at(root_fd.as_fd(), c"dir-link")
            .expect_err("open_dir_at must reject symlink");
        assert!(matches!(
            dir_err.raw_os_error(),
            Some(libc::ELOOP | libc::ENOTDIR)
        ));

        // `open_read_at` uses `O_NOFOLLOW` and must reject a symlink to a regular file.
        let read_err = open_read_at(root_fd.as_fd(), c"file-link")
            .expect_err("open_read_at must reject symlink");
        assert_eq!(read_err.raw_os_error(), Some(libc::ELOOP));

        // `create_new_at` uses `O_CREAT | O_EXCL | O_NOFOLLOW` and must reject a dangling symlink.
        let dangling = tmp.path().join("dangling-link");
        symlink(tmp.path().join("nonexistent-target"), &dangling).expect("dangling symlink");
        let create_err = create_new_at(root_fd.as_fd(), c"dangling-link")
            .expect_err("create_new_at must reject dangling symlink");
        assert!(matches!(
            create_err.raw_os_error(),
            Some(libc::EEXIST | libc::ELOOP)
        ));
    }
}
