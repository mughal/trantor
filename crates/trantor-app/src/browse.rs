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
    Others,
}

impl FileCategory {
    pub const ALL: [Self; 6] = [
        Self::Docs,
        Self::Sheets,
        Self::Pdfs,
        Self::Images,
        Self::Videos,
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
                "mts", "m2ts", "ts", "vob",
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

/// Visible file counts per category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CategoryCounts {
    pub docs: u64,
    pub sheets: u64,
    pub pdfs: u64,
    pub images: u64,
    pub videos: u64,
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
