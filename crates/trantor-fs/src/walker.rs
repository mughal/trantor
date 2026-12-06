//! The resumable, policy-enforcing directory walk.
//!
//! Order: depth-first with every directory's children sorted by name, so a
//! walk is deterministic and a checkpoint ("everything up to and including
//! this relative path is stored") is enough to resume: on restart, whole
//! subtrees before the checkpoint are skipped without being opened.

use crate::platform::{self, EntryFlags};
use crate::policy::{ContentProfile, PathPolicy};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use trantor_domain::ports::{DiscoverySink, FileEnumerator, ScanSession, ScanSummary};
use trantor_domain::{
    CancelToken, DiscoveredFile, ErrorKind, FileState, HiddenFilePolicy, RootKind, ScanRoot,
    SymlinkPolicy, TrantorError, TrantorResult,
};

/// `skip_reason` values written by the scanner. A file with a skip reason is
/// recorded by name and metadata but never opened for content.
pub mod reasons {
    pub const SENSITIVE_NAME: &str = "sensitive name";
    pub const CLOUD_ONLY: &str = "cloud-only: content not indexed";
    pub const LINK: &str = "link not followed";
    pub const LINK_OUTSIDE_ROOT: &str = "link target outside the root";
    pub const LINK_LOOP: &str = "link loop";
    pub const NOT_CONTENT_TYPE: &str = "metadata only: file type";
    pub const TOO_LARGE: &str = "metadata only: too large";
    pub const SYSTEM_FILE: &str = "system file";
    pub const ACCESS_DENIED: &str = "access denied";
}

/// Scanner settings that are not per-root policy.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Files per [`DiscoverySink::accept_batch`] call (and per checkpoint).
    pub batch_size: usize,
    /// Content types used when the root's `content_extensions` is empty.
    pub content_profile: ContentProfile,
    /// Apply [`crate::policy::EXTRA_SOFT_EXCLUDES`].
    pub soft_excludes: bool,
    /// Extra hard-denied directories, e.g. Trantor's own data directory.
    pub denied_paths: Vec<PathBuf>,
    /// Read a stable file identity (needed for rename detection). On Windows
    /// this opens each file with no data access.
    pub collect_identity: bool,
    /// Case-insensitive exclusion globs (default: on Windows).
    pub case_insensitive: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            batch_size: 500,
            content_profile: ContentProfile::default(),
            soft_excludes: true,
            denied_paths: Vec::new(),
            collect_identity: true,
            case_insensitive: cfg!(windows),
        }
    }
}

/// Filesystem scanner for approved roots. Implements
/// [`FileEnumerator`]; see [`Scanner::walk_session`] for resumable walks and
/// [`Scanner::scan_root`] for the full begin/walk/complete sequence.
#[derive(Debug, Clone, Default)]
pub struct Scanner {
    options: ScanOptions,
}

/// How a walk ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkEnd {
    /// Every eligible entry was enumerated and persisted.
    Completed,
    Cancelled,
    /// The root disappeared during the walk (volume unplugged, share gone).
    RootLost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WalkOutcome {
    pub summary: ScanSummary,
    pub end: WalkEnd,
}

#[derive(Debug, Serialize, Deserialize)]
struct Checkpoint {
    v: u32,
    after: String,
}

/// Encode a resume point: every entry up to and including `rel_path` (in walk
/// order) has been persisted.
#[must_use]
pub fn encode_checkpoint(rel_path: &str) -> String {
    serde_json::to_string(&Checkpoint {
        v: 1,
        after: rel_path.to_owned(),
    })
    .unwrap_or_default()
}

/// Decode a checkpoint written by [`encode_checkpoint`]; anything else
/// (older format, corruption) means "start from the beginning".
#[must_use]
pub fn decode_checkpoint(checkpoint: &str) -> Option<String> {
    serde_json::from_str::<Checkpoint>(checkpoint)
        .ok()
        .filter(|c| c.v == 1 && !c.after.is_empty())
        .map(|c| c.after)
}

/// Compare two relative paths in walk order (component by component).
#[must_use]
pub fn walk_order(a: &str, b: &str) -> Ordering {
    a.split('/').cmp(b.split('/'))
}

type CheckpointFn<'a> = &'a dyn Fn(&str) -> TrantorResult<()>;

impl Scanner {
    #[must_use]
    pub fn new(options: ScanOptions) -> Self {
        Self { options }
    }

    #[must_use]
    pub fn options(&self) -> &ScanOptions {
        &self.options
    }

    /// Walk `root` for scan `session`, resuming after `session.checkpoint`,
    /// and call `save_checkpoint` after each batch the sink has persisted.
    /// `summary.completed` is false when cancelled or when the root went
    /// away; only a completed walk may be followed by `complete_scan`.
    pub fn walk_session(
        &self,
        root: &ScanRoot,
        session: &ScanSession,
        sink: &dyn DiscoverySink,
        save_checkpoint: &dyn Fn(&str) -> TrantorResult<()>,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanSummary> {
        let resume = session.checkpoint.as_deref().and_then(decode_checkpoint);
        self.run(root, resume, sink, Some(save_checkpoint), cancel)
            .map(|o| o.summary)
    }

    pub(crate) fn run(
        &self,
        root: &ScanRoot,
        resume_after: Option<String>,
        sink: &dyn DiscoverySink,
        save_checkpoint: Option<CheckpointFn<'_>>,
        cancel: &CancelToken,
    ) -> TrantorResult<WalkOutcome> {
        check_root_allowed(root)?;
        if !root.path.is_dir() {
            return Err(TrantorError::new(
                ErrorKind::Offline,
                format!("{} is not reachable", root.path.display()),
            ));
        }
        let policy = PathPolicy::new(
            &root.policy,
            self.options.soft_excludes,
            &self.options.denied_paths,
            self.options.case_insensitive,
        )?;
        if policy.is_hard_denied(&root.path, true) {
            return Err(TrantorError::new(
                ErrorKind::Excluded,
                format!(
                    "{} is a protected system or credential location and cannot be indexed",
                    root.path.display()
                ),
            ));
        }
        let profile = if root.policy.content_extensions.is_empty() {
            self.options.content_profile.clone()
        } else {
            ContentProfile::from_extensions(&root.policy.content_extensions)
        };
        let follow = root.policy.symlinks == SymlinkPolicy::FollowWithinRoot;
        let canonical_root = if follow {
            Some(std::fs::canonicalize(&root.path)?)
        } else {
            None
        };
        let mut walk = Walk {
            options: &self.options,
            root,
            policy,
            profile,
            canonical_root,
            visited: HashSet::new(),
            resume_after,
            sink,
            save_checkpoint,
            batch: Vec::with_capacity(self.options.batch_size.max(1)),
            summary: ScanSummary::default(),
        };
        let end = walk.run(cancel)?;
        let mut summary = walk.summary;
        summary.completed = end == WalkEnd::Completed;
        Ok(WalkOutcome { summary, end })
    }
}

/// Refuse network roots without the explicit opt-in (ADR-0007 §1).
pub(crate) fn check_root_allowed(root: &ScanRoot) -> TrantorResult<()> {
    let network = root.kind == RootKind::Network || platform::is_network_path(&root.path);
    if network && !root.policy.allow_network {
        return Err(TrantorError::new(
            ErrorKind::Config,
            format!(
                "{} is a network location; enable \"include network location\" for this root first",
                root.path.display()
            ),
        ));
    }
    Ok(())
}

impl FileEnumerator for Scanner {
    /// Full walk from the beginning, without checkpoints.
    fn walk(
        &self,
        root: &ScanRoot,
        sink: &dyn DiscoverySink,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanSummary> {
        self.run(root, None, sink, None, cancel).map(|o| o.summary)
    }
}

struct Child {
    name: OsString,
    name_text: String,
    entry: io::Result<(EntryFlags, Metadata)>,
}

struct Frame {
    abs: PathBuf,
    rel: String,
    children: std::vec::IntoIter<Child>,
}

struct Walk<'a> {
    options: &'a ScanOptions,
    root: &'a ScanRoot,
    policy: PathPolicy,
    profile: ContentProfile,
    canonical_root: Option<PathBuf>,
    visited: HashSet<PathBuf>,
    resume_after: Option<String>,
    sink: &'a dyn DiscoverySink,
    save_checkpoint: Option<CheckpointFn<'a>>,
    batch: Vec<DiscoveredFile>,
    summary: ScanSummary,
}

enum Listing {
    Children(Vec<Child>),
    /// Recorded as unreadable; walk continues.
    Unreadable(String),
    /// The directory vanished; if the root vanished too, stop.
    Gone,
}

impl Walk<'_> {
    fn run(&mut self, cancel: &CancelToken) -> TrantorResult<WalkEnd> {
        if let Some(c) = &self.canonical_root {
            self.visited.insert(c.clone());
        }
        let mut stack = Vec::new();
        match self.list(&self.root.path.clone()) {
            Listing::Children(children) => stack.push(Frame {
                abs: self.root.path.clone(),
                rel: String::new(),
                children: children.into_iter(),
            }),
            Listing::Gone => return Ok(WalkEnd::RootLost),
            Listing::Unreadable(_) if self.root_lost() => return Ok(WalkEnd::RootLost),
            Listing::Unreadable(e) => {
                return Err(TrantorError::new(
                    ErrorKind::AccessDenied,
                    format!("cannot list {}: {e}", self.root.path.display()),
                ));
            }
        }

        while let Some(frame) = stack.last_mut() {
            if cancel.is_cancelled() {
                self.flush()?;
                return Ok(WalkEnd::Cancelled);
            }
            let Some(child) = frame.children.next() else {
                stack.pop();
                continue;
            };
            let abs = frame.abs.join(&child.name);
            let rel = if frame.rel.is_empty() {
                child.name_text.clone()
            } else {
                format!("{}/{}", frame.rel, child.name_text)
            };
            if let Some(next) = self.visit(child, abs, rel)? {
                match next {
                    Visit::Descend(abs, rel) => match self.list(&abs) {
                        Listing::Children(children) => stack.push(Frame {
                            abs,
                            rel,
                            children: children.into_iter(),
                        }),
                        Listing::Unreadable(e) => {
                            if self.root_lost() {
                                self.flush()?;
                                return Ok(WalkEnd::RootLost);
                            }
                            self.record_unreadable(abs, rel, &e)?;
                        }
                        Listing::Gone => {
                            if self.root_lost() {
                                self.flush()?;
                                return Ok(WalkEnd::RootLost);
                            }
                        }
                    },
                }
            }
        }
        self.flush()?;
        // An empty listing from a vanished volume must not look complete.
        if self.root_lost() {
            return Ok(WalkEnd::RootLost);
        }
        Ok(WalkEnd::Completed)
    }

    fn root_lost(&self) -> bool {
        !self.root.path.is_dir()
    }

    fn list(&self, dir: &Path) -> Listing {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Listing::Gone,
            Err(e) => return Listing::Unreadable(describe(&e)),
        };
        let mut children = Vec::new();
        for entry in entries {
            // A failing iterator entry carries no name; nothing to record.
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            children.push(Child {
                name_text: name.to_string_lossy().into_owned(),
                entry: platform::classify(&entry),
                name,
            });
        }
        children.sort_by(|a, b| a.name_text.cmp(&b.name_text).then(a.name.cmp(&b.name)));
        Listing::Children(children)
    }

    /// Handle one child; returns a directory to descend into.
    fn visit(&mut self, child: Child, abs: PathBuf, rel: String) -> TrantorResult<Option<Visit>> {
        let (flags, meta) = match child.entry {
            Ok(v) => v,
            Err(e) => {
                if self.already_done(&rel, false) {
                    return Ok(None);
                }
                self.record_unreadable(abs, rel, &describe(&e))?;
                return Ok(None);
            }
        };
        let treat_as_dir = flags.is_dir && !flags.is_link;
        if self.already_done(&rel, treat_as_dir || flags.is_link) {
            return Ok(None);
        }
        // Storage requires `/`-separated relative paths; a `\` inside a Unix
        // file name cannot be represented.
        if child.name_text.contains('\\') {
            self.summary.failed += 1;
            return Ok(None);
        }
        if self.policy.exclusion(&abs, &rel, flags.is_dir).is_some() {
            self.summary.skipped += 1;
            return Ok(None);
        }
        if flags.hidden && self.root.policy.hidden == HiddenFilePolicy::Skip {
            self.summary.skipped += 1;
            return Ok(None);
        }
        if flags.system {
            if flags.is_dir {
                // Real system folders ($Recycle.Bin, System Volume
                // Information) are hidden as well; a SYSTEM-only folder is
                // usually a user folder with a customised icon.
                if flags.hidden {
                    self.summary.skipped += 1;
                    return Ok(None);
                }
            } else {
                let mut f = self.discovered(&abs, &rel, &meta, flags);
                f.state = FileState::Excluded;
                f.skip_reason = Some(reasons::SYSTEM_FILE.into());
                f.identity = None;
                self.summary.skipped += 1;
                return self.push(f).map(|()| None);
            }
        }

        if flags.is_link {
            return self.visit_link(abs, rel, &meta, flags);
        }
        if flags.is_dir {
            if self.canonical_root.is_some() {
                // Following links: remember real directories so a link back
                // into them is recognised as a loop.
                if let Ok(real) = std::fs::canonicalize(&abs) {
                    self.visited.insert(real);
                }
            }
            return Ok(Some(Visit::Descend(abs, rel)));
        }
        let f = self.discovered(&abs, &rel, &meta, flags);
        self.summary.discovered += 1;
        self.push(f).map(|()| None)
    }

    fn visit_link(
        &mut self,
        abs: PathBuf,
        rel: String,
        meta: &Metadata,
        flags: EntryFlags,
    ) -> TrantorResult<Option<Visit>> {
        match self.root.policy.symlinks {
            SymlinkPolicy::Skip => {
                self.summary.skipped += 1;
                Ok(None)
            }
            SymlinkPolicy::RecordOnly => {
                self.record_link(&abs, &rel, meta, flags, reasons::LINK)?;
                Ok(None)
            }
            SymlinkPolicy::FollowWithinRoot => {
                let target = std::fs::canonicalize(&abs);
                let Some(root) = self.canonical_root.clone() else {
                    self.record_link(&abs, &rel, meta, flags, reasons::LINK)?;
                    return Ok(None);
                };
                let reason = match target {
                    Ok(t) if !t.starts_with(&root) => reasons::LINK_OUTSIDE_ROOT,
                    Ok(t) if t.is_dir() => {
                        if self.visited.insert(t) {
                            // Record the link itself, then walk through it.
                            self.record_link(&abs, &rel, meta, flags, reasons::LINK)?;
                            return Ok(Some(Visit::Descend(abs, rel)));
                        }
                        reasons::LINK_LOOP
                    }
                    // File links inside the root: the target is indexed at its
                    // own path already.
                    Ok(_) | Err(_) => reasons::LINK,
                };
                self.record_link(&abs, &rel, meta, flags, reason)?;
                Ok(None)
            }
        }
    }

    fn record_link(
        &mut self,
        abs: &Path,
        rel: &str,
        meta: &Metadata,
        flags: EntryFlags,
        reason: &str,
    ) -> TrantorResult<()> {
        let mut f = self.discovered(abs, rel, meta, flags);
        f.identity = None;
        f.skip_reason = Some(reason.to_owned());
        self.summary.discovered += 1;
        self.push(f)
    }

    fn record_unreadable(&mut self, abs: PathBuf, rel: String, error: &str) -> TrantorResult<()> {
        let mut f = DiscoveredFile::new(abs, rel);
        f.state = FileState::Unreadable;
        f.skip_reason = Some(error.to_owned());
        self.summary.failed += 1;
        self.push(f)
    }

    /// Resume: true if `rel` was fully handled before the checkpoint.
    fn already_done(&mut self, rel: &str, is_dir: bool) -> bool {
        let Some(after) = &self.resume_after else {
            return false;
        };
        if is_dir
            && after.len() > rel.len()
            && after.starts_with(rel)
            && after.as_bytes()[rel.len()] == b'/'
        {
            // The checkpoint is inside this directory: walk into it.
            return false;
        }
        if walk_order(rel, after) == Ordering::Greater {
            // Past the checkpoint; stop comparing.
            self.resume_after = None;
            return false;
        }
        true
    }

    fn discovered(
        &self,
        abs: &Path,
        rel: &str,
        meta: &Metadata,
        flags: EntryFlags,
    ) -> DiscoveredFile {
        let mut f = DiscoveredFile::new(abs, rel);
        f.size_bytes = if flags.is_dir { 0 } else { meta.len() };
        f.modified_at = meta.modified().ok().map(time::OffsetDateTime::from);
        f.created_at = meta.created().ok().map(time::OffsetDateTime::from);
        if self.options.collect_identity && !flags.cloud_only && !flags.is_link {
            f.identity = platform::identity(abs, meta);
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        f.skip_reason = if self.policy.is_sensitive_name(name) {
            Some(reasons::SENSITIVE_NAME)
        } else if flags.cloud_only {
            Some(reasons::CLOUD_ONLY)
        } else if !self.profile.wants(f.extension.as_deref()) {
            Some(reasons::NOT_CONTENT_TYPE)
        } else if meta.len() > self.root.policy.max_content_bytes {
            Some(reasons::TOO_LARGE)
        } else {
            None
        }
        .map(str::to_owned);
        f
    }

    fn push(&mut self, f: DiscoveredFile) -> TrantorResult<()> {
        self.batch.push(f);
        if self.batch.len() >= self.options.batch_size.max(1) {
            self.flush()?;
        }
        Ok(())
    }

    /// Persist the pending batch, then record the checkpoint.
    fn flush(&mut self) -> TrantorResult<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.batch);
        let last = batch.last().map(|f| f.rel_path.clone()).unwrap_or_default();
        self.sink.accept_batch(batch)?;
        if let Some(save) = self.save_checkpoint {
            save(&encode_checkpoint(&last))?;
        }
        Ok(())
    }
}

enum Visit {
    Descend(PathBuf, String),
}

fn describe(e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::PermissionDenied {
        reasons::ACCESS_DENIED.to_owned()
    } else {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_round_trip() {
        let cp = encode_checkpoint("a/b/c.txt");
        assert_eq!(decode_checkpoint(&cp).as_deref(), Some("a/b/c.txt"));
        assert_eq!(decode_checkpoint("garbage"), None);
        assert_eq!(decode_checkpoint(r#"{"v":9,"after":"x"}"#), None);
    }

    #[test]
    fn walk_order_is_component_wise() {
        assert_eq!(walk_order("a", "a/b"), Ordering::Less);
        // Plain string order would put "a b" before "a/b"; DFS visits a/b first.
        assert_eq!(walk_order("a/b", "a b"), Ordering::Less);
        assert_eq!(walk_order("a/z", "b"), Ordering::Less);
        assert_eq!(walk_order("b", "a/z"), Ordering::Greater);
    }
}
