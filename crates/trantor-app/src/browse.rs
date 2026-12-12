//! File-type categories and query-less browsing for the desktop dashboard.

use trantor_domain::{FileRecord, RootId};

/// Coarse file-type buckets shown on the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileCategory {
    Docs,
    Sheets,
    Pdfs,
    Images,
    Videos,
    /// Source code and scripts, split further by language.
    Code,
    /// Programs, libraries and installers (exe, dll, msi...), recognised
    /// by their first bytes even when renamed.
    Programs,
    Others,
}

impl FileCategory {
    pub const ALL: [Self; 8] = [
        Self::Docs,
        Self::Sheets,
        Self::Pdfs,
        Self::Images,
        Self::Videos,
        Self::Code,
        Self::Programs,
        Self::Others,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Docs => "Docs",
            Self::Sheets => "Sheets",
            Self::Pdfs => "PDFs",
            Self::Images => "Images",
            Self::Videos => "Videos",
            Self::Code => "Code",
            Self::Programs => "Programs",
            Self::Others => "Others",
        }
    }

    /// Extensions (lowercase, no dot) in this bucket. Empty for `Others`,
    /// which is everything not listed anywhere else.
    #[must_use]
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Docs => &[
                "doc", "docx", "docm", "dot", "dotx", "odt", "rtf", "txt", "md", "markdown",
                "pages", "ppt", "pptx", "pptm", "pps", "ppsx", "odp", "key", "wpd", "tex",
            ],
            Self::Sheets => &[
                "xls", "xlsx", "xlsm", "xlsb", "xlt", "xltx", "csv", "tsv", "ods", "numbers",
            ],
            Self::Pdfs => &["pdf"],
            Self::Images => &[
                "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "heic",
                "heif", "avif", "svg", "ico", "raw", "cr2", "cr3", "nef", "arw", "dng", "orf",
                "rw2", "psd",
            ],
            Self::Videos => &[
                "mp4", "m4v", "mov", "avi", "mkv", "wmv", "webm", "mpg", "mpeg", "3gp", "flv",
                "mts", "m2ts", "vob",
            ],
            Self::Code => CODE_EXTENSIONS,
            Self::Programs => &[
                "exe",
                "dll",
                "msi",
                "msix",
                "msixbundle",
                "appx",
                "appxbundle",
                "sys",
                "scr",
                "com",
                "cpl",
                "ocx",
                "drv",
                "efi",
                "elf",
                "macho",
                "so",
                "dylib",
                "apk",
                "aab",
                "ipa",
                "xapk",
                "jar",
                "war",
                "class",
                "dex",
                "pyc",
                "wasm",
                "o",
                "obj",
                "lib",
                "a",
                "deb",
                "rpm",
                "dmg",
                "pkg",
                "appimage",
                "snap",
                "flatpak",
            ],
            Self::Others => &[],
        }
    }

    /// Bucket of a lowercase extension.
    #[must_use]
    pub fn of_extension(ext: Option<&str>) -> Self {
        let Some(ext) = ext else { return Self::Others };
        let ext = ext.to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|c| c.extensions().contains(&ext.as_str()))
            .unwrap_or(Self::Others)
    }

    /// Every extension that belongs to a named (non-Others) bucket.
    #[must_use]
    pub fn all_known_extensions() -> Vec<String> {
        Self::ALL
            .iter()
            .flat_map(|c| c.extensions().iter().map(|e| (*e).to_owned()))
            .collect()
    }
}

/// Extension of every code file Trantor knows, with its language in
/// [`LANGUAGES`]. `ts` is TypeScript; MPEG transport streams named `.ts`
/// are recognised by their first bytes and counted as videos.
const LANGUAGES: &[(&str, &str)] = &[
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("cts", "TypeScript"),
    ("js", "JavaScript"),
    ("mjs", "JavaScript"),
    ("cjs", "JavaScript"),
    ("jsx", "JavaScript"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("kts", "Kotlin"),
    ("scala", "Scala"),
    ("groovy", "Groovy"),
    ("gradle", "Gradle"),
    ("py", "Python"),
    ("pyw", "Python"),
    ("pyi", "Python"),
    ("ipynb", "Jupyter"),
    ("c", "C"),
    ("h", "C/C++ header"),
    ("cpp", "C++"),
    ("cc", "C++"),
    ("cxx", "C++"),
    ("hpp", "C/C++ header"),
    ("hh", "C/C++ header"),
    ("cs", "C#"),
    ("csx", "C#"),
    ("fs", "F#"),
    ("vb", "Visual Basic"),
    ("vbs", "VBScript"),
    ("vba", "VBA"),
    ("bas", "Visual Basic"),
    ("go", "Go"),
    ("rs", "Rust"),
    ("swift", "Swift"),
    ("m", "Objective-C"),
    ("mm", "Objective-C"),
    ("dart", "Dart"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("pl", "Perl"),
    ("pm", "Perl"),
    ("lua", "Lua"),
    ("r", "R"),
    ("jl", "Julia"),
    ("hs", "Haskell"),
    ("ex", "Elixir"),
    ("exs", "Elixir"),
    ("erl", "Erlang"),
    ("clj", "Clojure"),
    ("ml", "OCaml"),
    ("pas", "Pascal"),
    ("f90", "Fortran"),
    ("cob", "COBOL"),
    ("asm", "Assembly"),
    ("s", "Assembly"),
    ("sh", "Shell"),
    ("bash", "Shell"),
    ("zsh", "Shell"),
    ("fish", "Shell"),
    ("bat", "Batch"),
    ("cmd", "Batch"),
    ("ps1", "PowerShell"),
    ("psm1", "PowerShell"),
    ("ahk", "AutoHotkey"),
    ("au3", "AutoIt"),
    ("sql", "SQL"),
    ("html", "HTML"),
    ("htm", "HTML"),
    ("xhtml", "HTML"),
    ("css", "CSS"),
    ("scss", "CSS"),
    ("sass", "CSS"),
    ("less", "CSS"),
    ("vue", "Vue"),
    ("svelte", "Svelte"),
    ("json", "JSON"),
    ("jsonl", "JSON"),
    ("xml", "XML"),
    ("xsd", "XML"),
    ("xsl", "XML"),
    ("yaml", "YAML"),
    ("yml", "YAML"),
    ("toml", "TOML"),
    ("ini", "INI"),
    ("proto", "Protocol Buffers"),
    ("cmake", "CMake"),
    ("makefile", "Makefile"),
    ("mk", "Makefile"),
    ("dockerfile", "Dockerfile"),
    ("csproj", "MSBuild"),
    ("vcxproj", "MSBuild"),
    ("sln", "Visual Studio"),
    ("tf", "Terraform"),
    ("hcl", "Terraform"),
    ("zig", "Zig"),
    ("sol", "Solidity"),
    ("v", "Verilog"),
    ("vhd", "VHDL"),
    ("tcl", "Tcl"),
    ("awk", "Awk"),
];

const CODE_EXTENSIONS: &[&str] = &[
    "ts",
    "tsx",
    "cts",
    "js",
    "mjs",
    "cjs",
    "jsx",
    "java",
    "kt",
    "kts",
    "scala",
    "groovy",
    "gradle",
    "py",
    "pyw",
    "pyi",
    "ipynb",
    "c",
    "h",
    "cpp",
    "cc",
    "cxx",
    "hpp",
    "hh",
    "cs",
    "csx",
    "fs",
    "vb",
    "vbs",
    "vba",
    "bas",
    "go",
    "rs",
    "swift",
    "m",
    "mm",
    "dart",
    "rb",
    "php",
    "pl",
    "pm",
    "lua",
    "r",
    "jl",
    "hs",
    "ex",
    "exs",
    "erl",
    "clj",
    "ml",
    "pas",
    "f90",
    "cob",
    "asm",
    "s",
    "sh",
    "bash",
    "zsh",
    "fish",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "ahk",
    "au3",
    "sql",
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "vue",
    "svelte",
    "json",
    "jsonl",
    "xml",
    "xsd",
    "xsl",
    "yaml",
    "yml",
    "toml",
    "ini",
    "proto",
    "cmake",
    "makefile",
    "mk",
    "dockerfile",
    "csproj",
    "vcxproj",
    "sln",
    "tf",
    "hcl",
    "zig",
    "sol",
    "v",
    "vhd",
    "tcl",
    "awk",
];

/// Language of a code file's type key (its extension, or what was
/// detected from its content), e.g. "ts" -> "TypeScript".
#[must_use]
pub fn code_language(ext: &str) -> Option<&'static str> {
    let ext = ext.to_ascii_lowercase();
    LANGUAGES.iter().find(|(e, _)| *e == ext).map(|(_, l)| *l)
}

/// Code files per language, most first (ties by name), from
/// `(type key, count)` rows. Rows that are not code are ignored.
#[must_use]
pub fn language_counts(rows: &[(Option<String>, u64)]) -> Vec<(String, u64)> {
    let mut by: std::collections::BTreeMap<&'static str, u64> = Default::default();
    for (ext, n) in rows {
        if let Some(l) = ext.as_deref().and_then(code_language) {
            *by.entry(l).or_default() += n;
        }
    }
    let mut out: Vec<(String, u64)> = by.into_iter().map(|(l, n)| (l.to_owned(), n)).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// "120 TypeScript, 45 Java, 3 more languages".
#[must_use]
pub fn languages_line(langs: &[(String, u64)], shown: usize) -> String {
    let mut parts: Vec<String> = langs
        .iter()
        .take(shown)
        .map(|(l, n)| format!("{n} {l}"))
        .collect();
    let rest = langs.len().saturating_sub(shown);
    if rest > 0 {
        parts.push(format!(
            "{rest} more language{}",
            if rest == 1 { "" } else { "s" }
        ));
    }
    parts.join(", ")
}

/// Visible file counts per category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CategoryCounts {
    pub docs: u64,
    pub sheets: u64,
    pub pdfs: u64,
    pub images: u64,
    pub videos: u64,
    pub code: u64,
    pub programs: u64,
    pub others: u64,
}

impl CategoryCounts {
    #[must_use]
    pub fn get(&self, c: FileCategory) -> u64 {
        match c {
            FileCategory::Docs => self.docs,
            FileCategory::Sheets => self.sheets,
            FileCategory::Pdfs => self.pdfs,
            FileCategory::Images => self.images,
            FileCategory::Videos => self.videos,
            FileCategory::Code => self.code,
            FileCategory::Programs => self.programs,
            FileCategory::Others => self.others,
        }
    }

    pub fn add(&mut self, c: FileCategory, n: u64) {
        let slot = match c {
            FileCategory::Docs => &mut self.docs,
            FileCategory::Sheets => &mut self.sheets,
            FileCategory::Pdfs => &mut self.pdfs,
            FileCategory::Images => &mut self.images,
            FileCategory::Videos => &mut self.videos,
            FileCategory::Code => &mut self.code,
            FileCategory::Programs => &mut self.programs,
            FileCategory::Others => &mut self.others,
        };
        *slot += n;
    }

    #[must_use]
    pub fn total(&self) -> u64 {
        FileCategory::ALL.iter().map(|c| self.get(*c)).sum()
    }

    /// Fold `(extension, count)` rows into buckets.
    #[must_use]
    pub fn from_extension_counts(rows: &[(Option<String>, u64)]) -> Self {
        let mut c = Self::default();
        for (ext, n) in rows {
            c.add(FileCategory::of_extension(ext.as_deref()), *n);
        }
        c
    }
}

/// Sort order of a file listing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowseOrder {
    #[default]
    Recent,
    Name,
    Largest,
}

/// A query-less listing: files of one category and/or one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseRequest {
    pub root: Option<RootId>,
    pub category: Option<FileCategory>,
    pub order: BrowseOrder,
    pub offset: u32,
    pub limit: u32,
}

impl Default for BrowseRequest {
    fn default() -> Self {
        Self {
            root: None,
            category: None,
            order: BrowseOrder::default(),
            offset: 0,
            limit: 200,
        }
    }
}

/// One page of a listing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrowsePage {
    pub files: Vec<FileRecord>,
    pub total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_one_bucket_each() {
        let mut seen = std::collections::HashSet::new();
        for e in FileCategory::all_known_extensions() {
            assert!(seen.insert(e.clone()), "{e} listed twice");
        }
        assert_eq!(FileCategory::of_extension(Some("PDF")), FileCategory::Pdfs);
        assert_eq!(
            FileCategory::of_extension(Some("xlsx")),
            FileCategory::Sheets
        );
        assert_eq!(
            FileCategory::of_extension(Some("zip")),
            FileCategory::Others
        );
        assert_eq!(FileCategory::of_extension(None), FileCategory::Others);
        assert_eq!(FileCategory::of_extension(Some("ts")), FileCategory::Code);
        assert_eq!(
            FileCategory::of_extension(Some("m2ts")),
            FileCategory::Videos
        );
        assert_eq!(
            FileCategory::of_extension(Some("DLL")),
            FileCategory::Programs
        );
        for e in FileCategory::Code.extensions() {
            assert!(code_language(e).is_some(), "{e} has no language");
        }
    }

    #[test]
    fn code_is_split_by_language() {
        let langs = language_counts(&[
            (Some("ts".into()), 100),
            (Some("tsx".into()), 20),
            (Some("java".into()), 45),
            (Some("py".into()), 3),
            (Some("pdf".into()), 9),
            (None, 2),
        ]);
        assert_eq!(
            langs,
            vec![
                ("TypeScript".to_owned(), 120),
                ("Java".to_owned(), 45),
                ("Python".to_owned(), 3)
            ]
        );
        assert_eq!(
            languages_line(&langs, 2),
            "120 TypeScript, 45 Java, 1 more language"
        );
    }

    #[test]
    fn counts_fold_by_bucket() {
        let c = CategoryCounts::from_extension_counts(&[
            (Some("pdf".into()), 3),
            (Some("jpg".into()), 2),
            (Some("png".into()), 1),
            (None, 4),
            (Some("zip".into()), 1),
        ]);
        assert_eq!((c.pdfs, c.images, c.others, c.total()), (3, 3, 5, 11));
    }
}
