// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Linux ABI and descriptor-relative, no-symlink absolute path opening.
//! No Linux O_NOFOLLOW_ANY equivalent is assumed: every ancestor is opened
//! independently with O_DIRECTORY | O_NOFOLLOW, from a pinned `/` descriptor.
#[cfg(not(target_arch = "x86_64"))]
compile_error!(
    "The v351 Linux ABI backend is qualified only for x86_64; other Linux architectures require explicit ABI validation."
);

use std::ffi::{CStr, CString, c_char, c_int};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::path::{Component, Path};

pub(crate) const O_RDONLY: c_int = 0;
pub(crate) const O_RDWR: c_int = 2;
pub(crate) const O_NONBLOCK: c_int = 0o4000;
pub(crate) const O_CREAT: c_int = 0o100;
pub(crate) const O_EXCL: c_int = 0o200;
pub(crate) const O_DIRECTORY: c_int = 0o200000;
pub(crate) const O_NOFOLLOW: c_int = 0o400000;
pub(crate) const O_CLOEXEC: c_int = 0o2000000;
pub(crate) const ENOENT: i32 = 2;
pub(crate) const RENAME_EXCL: c_int = 4;
pub(crate) const RENAME_EXCL4: c_int = 4;
pub(crate) const RENAME_SWAP2: c_int = 2;

unsafe extern "C" {
    #[link_name = "open"]
    fn c_open(path: *const c_char, flags: c_int, ...) -> c_int;
    pub(crate) fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    pub(crate) fn unlinkat(fd: c_int, path: *const c_char, flags: c_int) -> c_int;
    pub(crate) fn fchmod(fd: c_int, mode: u32) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// Read-only opening; all names traverse owned descriptors, with symlinks denied
/// for every ancestor and the leaf. Invalid lexical paths fail closed.
pub(crate) fn open_nofollow(path: &Path, flags: c_int) -> io::Result<File> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut names = Vec::new();
    for component in absolute.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => names.push(
                CString::new(name.as_encoded_bytes())
                    .map_err(|_| io::Error::from_raw_os_error(22))?,
            ),
            _ => return Err(io::Error::from_raw_os_error(22)),
        }
    }
    let slash = c"/";
    let rootfd = unsafe {
        c_open(
            slash.as_ptr(),
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
        )
    };
    if rootfd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut current = unsafe { File::from_raw_fd(rootfd) };
    for (index, name) in names.iter().enumerate() {
        let flags = if index + 1 == names.len() {
            flags | O_NOFOLLOW | O_CLOEXEC
        } else {
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC
        };
        let fd = unsafe { openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        current = unsafe { File::from_raw_fd(fd) };
    }
    Ok(current)
}

pub(crate) unsafe fn open(path: *const c_char, flags: c_int) -> c_int {
    let path = unsafe { CStr::from_ptr(path) };
    use std::os::unix::ffi::OsStrExt;
    match open_nofollow(
        Path::new(std::ffi::OsStr::from_bytes(path.to_bytes())),
        flags,
    ) {
        Ok(file) => file.into_raw_fd(),
        Err(error) => {
            unsafe {
                *__errno_location() = error.raw_os_error().unwrap_or(22);
            }
            -1
        }
    }
}

/// Translate Darwin's exact exclusive/exchange operations into Linux atomic
/// renameat2. Unsupported filesystems fail closed; no check-then-rename fallback.
pub(crate) unsafe fn renameatx_np(
    fromfd: c_int,
    from: *const c_char,
    tofd: c_int,
    to: *const c_char,
    flags: c_int,
) -> c_int {
    use rustix::fs::{RenameFlags, renameat_with};
    use std::os::fd::BorrowedFd;
    let linux_flags = match flags {
        RENAME_EXCL4 => RenameFlags::NOREPLACE,
        RENAME_SWAP2 => RenameFlags::EXCHANGE,
        _ => {
            unsafe {
                *__errno_location() = 22;
            }
            return -1;
        }
    };
    // musl need not export renameat2. Keep the same atomic syscall via rustix.
    // Callers hold both directory Files and both CStrings through the call.
    let result = unsafe {
        renameat_with(
            BorrowedFd::borrow_raw(fromfd),
            CStr::from_ptr(from),
            BorrowedFd::borrow_raw(tofd),
            CStr::from_ptr(to),
            linux_flags,
        )
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            unsafe { *__errno_location() = error.raw_os_error() };
            -1
        }
    }
}
