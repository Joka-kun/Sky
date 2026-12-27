// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::native_fs::Root;

/// The polling observer and the last synchronous publication check must
/// agree on which marker belongs to this run and what "still running" means.
pub(crate) struct CancelMarker {
    root: Root,
    dev: u64,
    inode: u64,
}

impl CancelMarker {
    pub(crate) fn new(root: Root, dev: u64, inode: u64) -> Self {
        Self { root, dev, inode }
    }

    pub(crate) fn cancelled(&self) -> bool {
        !matches!(self.root.read("cancel", 2), Ok(Some(snap))
            if snap.dev == self.dev
                && snap.inode == self.inode
                && snap.mode & 0o777 == 0o600
                && snap.bytes == b"0")
    }
}
