//! Scan roots and their inclusion/exclusion policy (`SPEC.md` §2.1).

use crate::{RootId, Timestamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A user-approved directory that Trantor may index. Nothing outside an
/// approved root is ever enumerated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanRoot {
    pub id: RootId,
    /// Canonical path as approved by the user.
    pub path: PathBuf,
    /// Human friendly label shown in the UI.
    pub display_name: String,
    pub kind: RootKind,
    pub policy: RootPolicy,
    pub state: RootState,
    /// Incremented on each completed full scan; files not seen in the latest
    /// *successful* generation may be marked missing.
    pub scan_generation: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_scan_completed_at: Option<Timestamp>,
}

/// Kind of volume a root lives on (ADR-0007 §1). Detected by `trantor-fs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RootKind {
    #[default]
    Fixed,
    Removable,
    /// Mapped drive or UNC path; requires `RootPolicy::allow_network`.
    Network,
    /// Reserved for a future provider-specific adapter.
    Cloud,
}

/// Volume identity recorded when a root is added, used to tell "offline"
/// from "different drive at the same letter" (ADR-0007 §6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct VolumeInfo {
    pub volume_guid: Option<String>,
    pub volume_serial: Option<u64>,
}

/// A root the user has approved but which has not been persisted yet.
/// `trantor-storage` assigns the [`RootId`] and returns a [`ScanRoot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewRoot {
    pub path: PathBuf,
    pub display_name: String,
    pub kind: RootKind,
    pub policy: RootPolicy,
    pub volume: VolumeInfo,
}

impl NewRoot {
    /// A fixed-disk root with default policy and a display name taken from the
    /// last path component.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        Self {
            path,
            display_name,
            kind: RootKind::default(),
            policy: RootPolicy::default(),
            volume: VolumeInfo::default(),
        }
    }
}

/// Lifecycle state of a root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootState {
    /// Approved but never scanned.
    NotScanned,
    Scanning,
    Paused,
    Idle,
    /// Volume disconnected; records retained, not purged.
    Offline,
    /// Root path no longer accessible (e.g. ACL change).
    Inaccessible,
}

/// How symbolic links and reparse points are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SymlinkPolicy {
    /// Record the link itself but never traverse it (safe default; prevents
    /// loops and scope escapes).
    #[default]
    RecordOnly,
    /// Follow links whose target stays inside the same root.
    FollowWithinRoot,
    /// Skip links entirely.
    Skip,
}

/// Handling of hidden/system files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HiddenFilePolicy {
    /// Default per ADR-0007: users keep real work in hidden/dot folders; exclusion lists still apply.
    #[default]
    Include,
    Skip,
}

/// Inclusion/exclusion policy for one root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootPolicy {
    /// Glob patterns (relative to root) excluded from enumeration.
    pub exclude_globs: Vec<String>,
    /// If non-empty, only these extensions (lowercase, no dot) are content
    /// indexed. Metadata is still recorded for every eligible file.
    pub content_extensions: Vec<String>,
    /// Files larger than this are metadata-only.
    pub max_content_bytes: u64,
    pub hidden: HiddenFilePolicy,
    pub symlinks: SymlinkPolicy,
    /// Network drives require explicit opt-in.
    pub allow_network: bool,
}

impl RootPolicy {
    /// Conservative defaults: common cache/build/secret directories excluded.
    pub const DEFAULT_EXCLUDES: &'static [&'static str] = &[
        "**/node_modules/**",
        "**/target/**",
        "**/.git/**",
        "**/__pycache__/**",
        "**/AppData/Local/Temp/**",
        "**/.ssh/**",
        "**/.gnupg/**",
        "**/*.kdbx",
    ];

    /// 64 MiB default content size limit (pending benchmarks).
    pub const DEFAULT_MAX_CONTENT_BYTES: u64 = 64 * 1024 * 1024;
}

impl Default for RootPolicy {
    fn default() -> Self {
        Self {
            exclude_globs: Self::DEFAULT_EXCLUDES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            content_extensions: Vec::new(),
            max_content_bytes: Self::DEFAULT_MAX_CONTENT_BYTES,
            hidden: HiddenFilePolicy::default(),
            symlinks: SymlinkPolicy::default(),
            allow_network: false,
        }
    }
}

impl ScanRoot {
    /// An unscanned root with the given id (used by storage and test mocks).
    pub fn from_new(id: RootId, new: NewRoot) -> Self {
        Self {
            id,
            path: new.path,
            display_name: new.display_name,
            kind: new.kind,
            policy: new.policy,
            state: RootState::NotScanned,
            scan_generation: 0,
            last_scan_completed_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_is_conservative() {
        let p = RootPolicy::default();
        assert!(!p.allow_network);
        assert_eq!(p.symlinks, SymlinkPolicy::RecordOnly);
        assert_eq!(p.hidden, HiddenFilePolicy::Include);
        assert!(p.exclude_globs.iter().any(|g| g.contains(".ssh")));
    }

    #[test]
    fn new_root_is_not_scanned() {
        let r = ScanRoot::from_new(RootId::new(1), NewRoot::new("fixtures/docs"));
        assert_eq!(r.state, RootState::NotScanned);
        assert_eq!(r.display_name, "docs");
        assert_eq!(r.scan_generation, 0);
        assert_eq!(r.kind, RootKind::Fixed);
    }
}
