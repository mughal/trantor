//! Path rules applied during a walk (ADR-0007 §2): the built-in hard deny
//! list, per-root exclusion globs, the scanner's extra soft excludes, the
//! sensitive-name rule, and the content profile (ADR-0003 §8).
//!
//! All glob matching uses gitignore-style semantics on `/`-separated paths:
//!
//! - `*` and `?` never cross `/`; `**` matches any number of directories.
//! - A pattern without `/` (e.g. `*.tmp`, `node_modules`) matches at any depth.
//! - A leading `/` anchors the pattern at the root.
//! - A trailing `/` makes the pattern match directories only.
//! - `dir/**` also matches `dir` itself, so the directory is pruned instead of
//!   being opened and then having every child rejected.
//! - Case-insensitive on Windows (configurable), NFC-normalised.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use trantor_domain::{ErrorKind, RootPolicy, TrantorError, TrantorResult};
use unicode_normalization::UnicodeNormalization;

/// Built-in locations that are never enumerated and cannot be re-enabled
/// (ADR-0007 §2 layer 1). Matched against the absolute path.
pub const HARD_DENY: &[&str] = &[
    // Operating system and installed programs.
    "?:/Windows/",
    "?:/Program Files*/",
    "?:/ProgramData/",
    "**/$Recycle.Bin/",
    "**/System Volume Information/",
    "?:/pagefile.sys",
    "?:/hiberfil.sys",
    "?:/swapfile.sys",
    // Windows credential and DPAPI stores.
    "**/AppData/Roaming/Microsoft/Credentials/",
    "**/AppData/Roaming/Microsoft/Protect/",
    "**/AppData/Local/Microsoft/Credentials/",
    "**/AppData/Local/Microsoft/Vault/",
    // Browser profiles (cookies, saved passwords, history).
    "**/AppData/Local/Google/Chrome/User Data/",
    "**/AppData/Local/Chromium/User Data/",
    "**/AppData/Local/Microsoft/Edge/User Data/",
    "**/AppData/Local/BraveSoftware/*/User Data/",
    "**/AppData/Roaming/Opera Software/",
    "**/AppData/Roaming/Mozilla/Firefox/Profiles/",
    "**/.mozilla/",
    "**/.config/google-chrome/",
    "**/.config/chromium/",
    // Keys and password manager vaults.
    "**/.ssh/",
    "**/.gnupg/",
    "**/*.kdbx",
    "**/*.1pif",
    "**/*.opvault",
];

/// Soft excludes added by the scanner on top of
/// [`RootPolicy::DEFAULT_EXCLUDES`] (ADR-0007 §2 layer 3), matched against
/// the root-relative path. Disabled with [`crate::ScanOptions::soft_excludes`].
pub const EXTRA_SOFT_EXCLUDES: &[&str] = &[
    "*.tmp",
    "~$*",
    "Thumbs.db",
    "**/.venv/**",
    "**/.cache/**",
    "**/AppData/Local/Microsoft/Windows/Explorer/**",
    "**/AppData/Local/**/Cache/**",
    "**/AppData/Local/**/Code Cache/**",
    "**/AppData/Local/**/GPUCache/**",
];

/// File names indexed by name and metadata only, never opened for content
/// (ADR-0007 "sensitive-name rule").
pub const SENSITIVE_NAMES: &[&str] = &[
    ".env*",
    "*.pem",
    "*.key",
    "*.pfx",
    "*.p12",
    "id_rsa*",
    "id_ed25519*",
    "credentials*",
    "secrets*",
];

/// Document extensions whose content is indexed by default (ADR-0003 §8).
pub const DOCUMENT_EXTENSIONS: &[&str] = &[
    "pdf", "docx", "doc", "xlsx", "xls", "pptx", "ppt", "odt", "ods", "odp", "rtf", "txt", "md",
    "csv", "html", "htm", "eml", "msg",
];

/// Image extensions whose content is indexed by default (ADR-0003 §8).
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "heic",
];

/// Which file types get content work (extraction, embedding, image
/// hashing). Every other file is still recorded by name and metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentProfile {
    extensions: BTreeSet<String>,
}

impl ContentProfile {
    /// The owner's default: documents, PDFs and images (ADR-0003 §8).
    #[must_use]
    pub fn documents_and_images() -> Self {
        Self::from_extensions(DOCUMENT_EXTENSIONS.iter().chain(IMAGE_EXTENSIONS))
    }

    /// Exactly these extensions (case-insensitive, with or without a dot).
    pub fn from_extensions<I, S>(extensions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            extensions: extensions
                .into_iter()
                .map(|e| e.as_ref().trim_start_matches('.').to_lowercase())
                .filter(|e| !e.is_empty())
                .collect(),
        }
    }

    /// Whether a file with this (lowercase) extension gets content work.
    #[must_use]
    pub fn wants(&self, extension: Option<&str>) -> bool {
        extension.is_some_and(|e| self.extensions.contains(e))
    }

    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.extensions.iter().map(String::as_str)
    }
}

impl Default for ContentProfile {
    fn default() -> Self {
        Self::documents_and_images()
    }
}

/// A compiled set of gitignore-style globs.
#[derive(Debug, Clone)]
pub struct GlobRules {
    any: GlobSet,
    dir_only: GlobSet,
}

impl GlobRules {
    /// Compile `patterns`; an invalid pattern is a `Config` error naming it.
    pub fn new<I, S>(patterns: I, case_insensitive: bool) -> TrantorResult<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut any = GlobSetBuilder::new();
        let mut dir_only = GlobSetBuilder::new();
        for pattern in patterns {
            let original = pattern.as_ref();
            let mut p = original.trim().replace('\\', "/");
            if p.is_empty() {
                continue;
            }
            let only_dirs = p.ends_with('/');
            p = p.trim_end_matches('/').to_owned();
            if let Some(anchored) = p.strip_prefix('/') {
                p = anchored.to_owned();
            } else if !p.contains('/') {
                p = format!("**/{p}");
            }
            let p: String = p.nfc().collect();
            let build = |glob: &str| {
                GlobBuilder::new(glob)
                    .case_insensitive(case_insensitive)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .map_err(|e| {
                        TrantorError::new(
                            ErrorKind::Config,
                            format!("invalid exclusion pattern {original:?}: {e}"),
                        )
                    })
            };
            if only_dirs {
                dir_only.add(build(&p)?);
                // Everything below a denied directory is denied too.
                any.add(build(&format!("{p}/**"))?);
            } else {
                any.add(build(&p)?);
            }
            if let Some(dir) = p.strip_suffix("/**")
                && !dir.is_empty()
            {
                dir_only.add(build(dir)?);
            }
        }
        let finish = |b: GlobSetBuilder| {
            b.build().map_err(|e| {
                TrantorError::new(ErrorKind::Config, format!("exclusion patterns: {e}"))
            })
        };
        Ok(Self {
            any: finish(any)?,
            dir_only: finish(dir_only)?,
        })
    }

    /// Whether `path` (`/`-separated, NFC) matches.
    #[must_use]
    pub fn is_match(&self, path: &str, is_dir: bool) -> bool {
        self.any.is_match(path) || (is_dir && self.dir_only.is_match(path))
    }
}

/// Why an entry is not enumerated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exclusion {
    /// Built-in hard deny list or an explicitly denied path (Trantor's own
    /// data directory). Cannot be overridden.
    HardDeny,
    /// A root exclusion glob or a scanner soft exclude.
    Rule,
}

/// The path policy of one root during one walk.
#[derive(Debug, Clone)]
pub struct PathPolicy {
    hard: GlobRules,
    denied_prefixes: Vec<String>,
    rules: GlobRules,
    sensitive: GlobRules,
    case_insensitive: bool,
}

impl PathPolicy {
    /// Build the policy for a root.
    ///
    /// `denied_paths` are absolute directories that are hard-denied in
    /// addition to [`HARD_DENY`] (e.g. Trantor's data directory). The
    /// `%WINDIR%`, `%ProgramFiles%` and `%ProgramData%` locations of this
    /// machine are added automatically when those variables are set.
    pub fn new(
        policy: &RootPolicy,
        soft_excludes: bool,
        denied_paths: &[PathBuf],
        case_insensitive: bool,
    ) -> TrantorResult<Self> {
        let hard = GlobRules::new(HARD_DENY, true)?;
        let mut denied_prefixes: Vec<String> = denied_paths
            .iter()
            .map(|p| normalize_abs(p))
            .filter(|p| !p.is_empty())
            .collect();
        for var in [
            "WINDIR",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
        ] {
            if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                denied_prefixes.push(normalize_abs(Path::new(&v)));
            }
        }
        let extra: &[&str] = if soft_excludes {
            EXTRA_SOFT_EXCLUDES
        } else {
            &[]
        };
        let rules = GlobRules::new(
            policy
                .exclude_globs
                .iter()
                .map(String::as_str)
                .chain(extra.iter().copied()),
            case_insensitive,
        )?;
        let sensitive = GlobRules::new(SENSITIVE_NAMES, true)?;
        Ok(Self {
            hard,
            denied_prefixes,
            rules,
            sensitive,
            case_insensitive,
        })
    }

    /// Whether an absolute path is on the hard deny list.
    #[must_use]
    pub fn is_hard_denied(&self, abs: &Path, is_dir: bool) -> bool {
        let norm = normalize_abs(abs);
        self.hard.is_match(&norm, is_dir)
            || self
                .denied_prefixes
                .iter()
                .any(|prefix| within(&norm, prefix, true))
    }

    /// Check an entry, by absolute path and root-relative path, against the
    /// hard deny list and then the exclusion rules (first match wins).
    #[must_use]
    pub fn exclusion(&self, abs: &Path, rel: &str, is_dir: bool) -> Option<Exclusion> {
        if self.is_hard_denied(abs, is_dir) {
            Some(Exclusion::HardDeny)
        } else if self.rules.is_match(&nfc(rel), is_dir) {
            Some(Exclusion::Rule)
        } else {
            None
        }
    }

    /// Whether a file name triggers the sensitive-name rule.
    #[must_use]
    pub fn is_sensitive_name(&self, name: &str) -> bool {
        // Matched as a root-level relative path, so only the name counts.
        self.sensitive.is_match(&nfc(name), false)
    }

    #[must_use]
    pub fn case_insensitive(&self) -> bool {
        self.case_insensitive
    }
}

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Absolute path as `/`-separated NFC text without the `\\?\` prefix
/// (`\\?\UNC\server\share` becomes `//server/share`).
#[must_use]
pub fn normalize_abs(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = if let Some(unc) = s.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else if let Some(local) = s.strip_prefix("//?/") {
        local.to_owned()
    } else {
        s
    };
    let s = s.trim_end_matches('/');
    nfc(s)
}

/// Whether `path` equals `prefix` or lies below it (component-aware).
fn within(path: &str, prefix: &str, case_insensitive: bool) -> bool {
    let (path, prefix) = if case_insensitive {
        (path.to_lowercase(), prefix.to_lowercase())
    } else {
        (path.to_owned(), prefix.to_owned())
    };
    path == prefix
        || path
            .strip_prefix(&prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(patterns: &[&str]) -> GlobRules {
        GlobRules::new(patterns, true).expect("compile")
    }

    #[test]
    fn glob_rule_table() {
        // (patterns, path, is_dir, expected)
        let cases: &[(&[&str], &str, bool, bool)] = &[
            (&["**/node_modules/**"], "web/node_modules", true, true),
            (
                &["**/node_modules/**"],
                "web/node_modules/x.js",
                false,
                true,
            ),
            (&["**/node_modules/**"], "node_modules", true, true),
            (&["**/node_modules/**"], "web/node_modules", false, false),
            (&["*.tmp"], "a/b/c.TMP", false, true),
            (&["*.tmp"], "a/b/c.tmpx", false, false),
            (&["/build"], "build", true, true),
            (&["/build"], "src/build", true, false),
            (&["drafts/"], "x/drafts", true, true),
            (&["drafts/"], "x/drafts", false, false),
            (&["drafts/"], "x/drafts/a.txt", false, true),
            (&["secret/*.txt"], "secret/a.txt", false, true),
            (&["secret/*.txt"], "secret/deep/a.txt", false, false),
            (&["**/Private/**"], "Work/private/plan.docx", false, true),
            (&["~$*"], "Docs/~$report.docx", false, true),
            (&[r"Archive\Old"], "Archive/Old", true, true),
        ];
        for (patterns, path, is_dir, expected) in cases {
            assert_eq!(
                rules(patterns).is_match(path, *is_dir),
                *expected,
                "{patterns:?} vs {path} (dir: {is_dir})"
            );
        }
    }

    #[test]
    fn case_sensitive_mode() {
        let r = GlobRules::new(["*.TMP"], false).expect("compile");
        assert!(!r.is_match("a.tmp", false));
        assert!(r.is_match("a.TMP", false));
    }

    #[test]
    fn invalid_glob_is_config_error() {
        let err = GlobRules::new(["a/[b"], true).expect_err("invalid");
        assert_eq!(err.kind, ErrorKind::Config);
        assert!(err.message.contains("a/[b"));
    }

    #[test]
    fn hard_deny_table() {
        let p = PathPolicy::new(&RootPolicy::default(), true, &[], true).expect("policy");
        let denied = [
            (r"C:\Windows", true),
            (r"C:\Windows\System32\drivers\etc\hosts", false),
            (r"\\?\C:\Program Files (x86)", true),
            (r"D:\$Recycle.Bin", true),
            (r"C:\Users\a\AppData\Roaming\Microsoft\Protect", true),
            (r"C:\Users\a\AppData\Local\Google\Chrome\User Data", true),
            (r"C:\Users\a\.ssh", true),
            (r"C:\Users\a\.ssh\id_rsa", false),
            (r"C:\Users\a\Documents\vault.KDBX", false),
            (r"C:\pagefile.sys", false),
            ("/home/a/.gnupg", true),
        ];
        for (path, is_dir) in denied {
            assert!(p.is_hard_denied(Path::new(path), is_dir), "{path}");
        }
        let allowed = [
            (r"C:\Users\a\Documents", true),
            (r"C:\Users\a\Documents\Windows notes.docx", false),
            (r"D:\Photos\pagefile.sys.jpg", false),
            (r"C:\Users\a\Documents\Program Files list.txt", false),
        ];
        for (path, is_dir) in allowed {
            assert!(!p.is_hard_denied(Path::new(path), is_dir), "{path}");
        }
    }

    #[test]
    fn hard_deny_beats_user_rules_and_cannot_be_disabled() {
        let policy = RootPolicy {
            exclude_globs: Vec::new(),
            ..RootPolicy::default()
        };
        let p = PathPolicy::new(&policy, false, &[], true).expect("policy");
        assert_eq!(
            p.exclusion(Path::new("/home/a/.ssh"), ".ssh", true),
            Some(Exclusion::HardDeny)
        );
        assert_eq!(p.exclusion(Path::new("/home/a/x"), "x", true), None);
    }

    #[test]
    fn denied_paths_are_component_aware() {
        let data = PathBuf::from("/var/lib/Trantor");
        let p = PathPolicy::new(&RootPolicy::default(), true, &[data], true).expect("policy");
        assert!(p.is_hard_denied(Path::new("/var/lib/trantor"), true));
        assert!(p.is_hard_denied(Path::new("/var/lib/Trantor/index.sqlite3"), false));
        assert!(!p.is_hard_denied(Path::new("/var/lib/Trantor2"), true));
    }

    #[test]
    fn root_policy_and_soft_excludes() {
        let mut policy = RootPolicy::default();
        policy.exclude_globs.push("**/Private/**".into());
        let with_soft = PathPolicy::new(&policy, true, &[], true).expect("policy");
        let abs = Path::new("/r/x");
        assert_eq!(
            with_soft.exclusion(abs, "Work/Private", true),
            Some(Exclusion::Rule)
        );
        assert_eq!(
            with_soft.exclusion(abs, "code/target", true),
            Some(Exclusion::Rule)
        );
        assert_eq!(
            with_soft.exclusion(abs, "a/b.tmp", false),
            Some(Exclusion::Rule)
        );
        let without_soft = PathPolicy::new(&policy, false, &[], true).expect("policy");
        assert_eq!(without_soft.exclusion(abs, "a/b.tmp", false), None);
    }

    #[test]
    fn sensitive_names() {
        let p = PathPolicy::new(&RootPolicy::default(), true, &[], true).expect("policy");
        for name in [
            ".env",
            ".env.local",
            "server.PEM",
            "a.key",
            "cert.pfx",
            "id_rsa.pub",
            "id_ed25519",
            "Credentials.json",
            "secrets.yaml",
        ] {
            assert!(p.is_sensitive_name(name), "{name}");
        }
        for name in ["environment.md", "keynote.pdf", "my-secrets-plan.docx"] {
            assert!(!p.is_sensitive_name(name), "{name}");
        }
    }

    #[test]
    fn content_profile_defaults_to_documents_and_images() {
        let p = ContentProfile::default();
        for ext in ["pdf", "docx", "txt", "jpg", "png", "heic"] {
            assert!(p.wants(Some(ext)), "{ext}");
        }
        for ext in ["exe", "dll", "zip", "rs", "mp4"] {
            assert!(!p.wants(Some(ext)), "{ext}");
        }
        assert!(!p.wants(None));
        let custom = ContentProfile::from_extensions([".RS", "toml", ""]);
        assert_eq!(custom.extensions().collect::<Vec<_>>(), ["rs", "toml"]);
    }

    #[test]
    fn abs_normalisation() {
        assert_eq!(normalize_abs(Path::new(r"\\?\C:\Users\a\")), "C:/Users/a");
        assert_eq!(
            normalize_abs(Path::new(r"\\?\UNC\server\share\x")),
            "//server/share/x"
        );
    }
}
