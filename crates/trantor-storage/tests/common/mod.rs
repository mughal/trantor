//! Shared helpers for storage integration tests. All data is synthetic.
#![allow(dead_code)]

use std::path::PathBuf;
use time::macros::datetime;
use trantor_domain::{DiscoveredFile, FileIdentity, NewRoot, ScanRoot};
use trantor_storage::{RootRepository, Store};

/// An absolute base directory on this platform (never touched on disk).
pub fn base() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\TrantorTest")
    } else {
        PathBuf::from("/trantor-test")
    }
}

pub fn add_root(store: &Store, name: &str) -> ScanRoot {
    store
        .add_root(NewRoot::new(base().join(name)))
        .expect("add root")
}

/// A present file under `root` with fixed metadata.
pub fn file(root: &ScanRoot, rel: &str) -> DiscoveredFile {
    let mut path = root.path.clone();
    path.extend(rel.split('/'));
    let mut f = DiscoveredFile::new(path, rel);
    f.size_bytes = 1_000;
    f.modified_at = Some(datetime!(2026-03-14 09:26:53 UTC));
    f
}

/// Same as [`file`] with a stable filesystem identity.
pub fn file_with_id(root: &ScanRoot, rel: &str, file_index: u128) -> DiscoveredFile {
    let mut f = file(root, rel);
    f.identity = Some(FileIdentity {
        volume_id: 0xDEAD_BEEF,
        file_index,
    });
    f
}
