//! Platform-specific facts about directory entries and volumes, behind a
//! small portable surface so the walker has no `cfg` branches.
//!
//! On Windows, attributes come from the directory listing
//! (`FindNextFileW` data via `DirEntry::metadata`), so classifying an entry
//! never opens it. File identity needs a handle: it is opened with no data
//! access (`file-id`), never for cloud placeholders or links.

use std::fs::{DirEntry, Metadata};
use std::io;
use std::path::Path;
use trantor_domain::{ErrorKind, FileIdentity, RootKind, TrantorError, TrantorResult, VolumeInfo};

/// `FILE_ATTRIBUTE_HIDDEN`.
pub const ATTR_HIDDEN: u32 = 0x2;
/// `FILE_ATTRIBUTE_SYSTEM`.
pub const ATTR_SYSTEM: u32 = 0x4;
/// `FILE_ATTRIBUTE_OFFLINE`.
pub const ATTR_OFFLINE: u32 = 0x1000;
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN`.
pub const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// What the walker needs to know about one directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EntryFlags {
    pub is_dir: bool,
    /// Symbolic link or junction / mount point (a name-surrogate reparse
    /// point). Other reparse points (OneDrive, dedup) are not links.
    pub is_link: bool,
    pub hidden: bool,
    pub system: bool,
    /// Cloud placeholder whose content is not on disk (ADR-0007 §5).
    pub cloud_only: bool,
}

/// Flags implied by Windows file attributes.
#[must_use]
pub fn flags_from_attributes(attributes: u32) -> EntryFlags {
    EntryFlags {
        hidden: attributes & ATTR_HIDDEN != 0,
        system: attributes & ATTR_SYSTEM != 0,
        cloud_only: attributes & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS)
            != 0,
        ..EntryFlags::default()
    }
}

/// Classify an entry without following links. Returns the entry's own
/// metadata (for a link: the link's, not the target's).
pub fn classify(entry: &DirEntry) -> io::Result<(EntryFlags, Metadata)> {
    let meta = entry.metadata()?;
    let file_type = meta.file_type();
    let mut flags = platform_flags(entry, &meta);
    flags.is_link = file_type.is_symlink();
    flags.is_dir = file_type.is_dir();
    if flags.is_link {
        flags.is_dir = is_dir_link(&meta);
    }
    Ok((flags, meta))
}

#[cfg(windows)]
fn platform_flags(_entry: &DirEntry, meta: &Metadata) -> EntryFlags {
    use std::os::windows::fs::MetadataExt;
    flags_from_attributes(meta.file_attributes())
}

#[cfg(not(windows))]
fn platform_flags(entry: &DirEntry, _meta: &Metadata) -> EntryFlags {
    EntryFlags {
        hidden: entry.file_name().as_encoded_bytes().first() == Some(&b'.'),
        ..EntryFlags::default()
    }
}

#[cfg(windows)]
fn is_dir_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    meta.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
fn is_dir_link(_meta: &Metadata) -> bool {
    // Unix links have no directory flavour; the walker checks the target
    // only when it may follow the link.
    false
}

/// Stable identity of a file (volume serial + file index / inode).
#[cfg(windows)]
pub fn identity(path: &Path, _meta: &Metadata) -> Option<FileIdentity> {
    match file_id::get_file_id(path).ok()? {
        file_id::FileId::HighRes {
            volume_serial_number,
            file_id,
        } => Some(FileIdentity {
            volume_id: volume_serial_number,
            file_index: file_id,
        }),
        file_id::FileId::LowRes {
            volume_serial_number,
            file_index,
        } => Some(FileIdentity {
            volume_id: u64::from(volume_serial_number),
            file_index: u128::from(file_index),
        }),
        file_id::FileId::Inode {
            device_id,
            inode_number,
        } => Some(FileIdentity {
            volume_id: device_id,
            file_index: u128::from(inode_number),
        }),
    }
}

/// Stable identity of a file (volume serial + file index / inode).
#[cfg(unix)]
pub fn identity(_path: &Path, meta: &Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Some(FileIdentity {
        volume_id: meta.dev(),
        file_index: u128::from(meta.ino()),
    })
}

#[cfg(not(any(unix, windows)))]
pub fn identity(_path: &Path, _meta: &Metadata) -> Option<FileIdentity> {
    None
}

/// Whether a path names a network location. UNC paths always do; on
/// Windows a mapped drive letter is detected by resolving the path, which
/// turns `Z:\` into `\\?\UNC\server\share`.
#[must_use]
pub fn is_network_path(path: &Path) -> bool {
    if is_unc_text(&path.to_string_lossy()) {
        return true;
    }
    if cfg!(windows)
        && let Ok(resolved) = std::fs::canonicalize(path)
    {
        return is_unc_text(&resolved.to_string_lossy());
    }
    false
}

fn is_unc_text(s: &str) -> bool {
    let s = s.replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(r"UNC\");
    }
    // `\\.\` is a device path, not a share.
    s.starts_with(r"\\") && !s.starts_with(r"\\.\")
}

/// Kind and volume identity of a folder the user wants to add as a root
/// (ADR-0007 §1, §6). `NotFound` if it does not exist, `InvalidInput` if it
/// is not a directory.
///
/// Limitations: removable drives are reported as `Fixed` (telling them
/// apart needs `GetDriveTypeW`; offline handling does not depend on it), and
/// the volume GUID is not read yet.
pub fn inspect_root(path: &Path) -> TrantorResult<(RootKind, VolumeInfo)> {
    let meta = std::fs::metadata(path).map_err(|e| {
        TrantorError::new(io_kind(&e), format!("cannot open {}: {e}", path.display()))
    })?;
    if !meta.is_dir() {
        return Err(TrantorError::new(
            ErrorKind::InvalidInput,
            format!("{} is not a folder", path.display()),
        ));
    }
    let kind = if is_network_path(path) {
        RootKind::Network
    } else {
        RootKind::Fixed
    };
    let volume = VolumeInfo {
        volume_guid: None,
        volume_serial: identity(path, &meta).map(|i| i.volume_id),
    };
    Ok((kind, volume))
}

/// `ErrorKind` for an I/O error (same mapping as `From<io::Error>`).
pub(crate) fn io_kind(e: &io::Error) -> ErrorKind {
    TrantorError::from(io::Error::new(e.kind(), String::new())).kind
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_flags() {
        assert_eq!(flags_from_attributes(0x20), EntryFlags::default());
        let f = flags_from_attributes(ATTR_HIDDEN | ATTR_SYSTEM);
        assert!(f.hidden && f.system && !f.cloud_only);
        for cloud in [
            ATTR_OFFLINE,
            ATTR_RECALL_ON_OPEN,
            ATTR_RECALL_ON_DATA_ACCESS,
        ] {
            assert!(
                flags_from_attributes(cloud | 0x400).cloud_only,
                "{cloud:#x}"
            );
        }
    }

    #[test]
    fn unc_detection() {
        for p in [
            r"\\server\share",
            r"\\?\UNC\server\share\x",
            "//server/share",
        ] {
            assert!(is_unc_text(p), "{p}");
        }
        for p in [
            r"C:\Users",
            r"\\?\C:\Users",
            r"\\.\PhysicalDrive0",
            "/home/a",
        ] {
            assert!(!is_unc_text(p), "{p}");
        }
    }

    #[test]
    fn inspect_existing_and_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (kind, volume) = inspect_root(dir.path()).expect("inspect");
        assert_eq!(kind, RootKind::Fixed);
        assert!(volume.volume_serial.is_some());
        let missing = inspect_root(&dir.path().join("nope")).expect_err("missing");
        assert_eq!(missing.kind, ErrorKind::NotFound);
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "x").expect("write");
        assert_eq!(
            inspect_root(&file).expect_err("file").kind,
            ErrorKind::InvalidInput
        );
    }
}
