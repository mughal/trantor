//! Ranking for Trantor's hybrid search: merges keyword results (file names,
//! paths and document text from FTS5) with semantic results (nearest chunks
//! by embedding) into one stable list.
//!
//! Rules:
//! 1. File-name matches (exact, then partial) always come first, in keyword
//!    order: if you typed a file's name you want that file.
//! 2. The rest (content and path matches from keyword search, and semantic
//!    matches) are fused with Reciprocal Rank Fusion (k = 60), which needs no
//!    score calibration between BM25 and cosine similarity.
//! 3. A file appears once. A file found by both keyword and meaning keeps
//!    its keyword hit (exact excerpt) and gets both rank contributions.
//! 4. Ties keep keyword order, then semantic order, so pages are stable.

use std::collections::HashMap;
use trantor_domain::ports::CrateStatus;
use trantor_domain::{FileId, MatchKind, SearchHit};

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 3,
    implemented: true,
};

/// RRF constant (Cormack et al. 2009).
pub const RRF_K: f32 = 60.0;

/// Merge keyword and semantic hits; see the crate docs for the rules.
/// `score` on the returned hits is the fused score (comparable only within
/// this list).
#[must_use]
pub fn fuse(keyword: Vec<SearchHit>, semantic: Vec<SearchHit>) -> Vec<SearchHit> {
    let is_name =
        |h: &SearchHit| matches!(h.match_kind, MatchKind::ExactFilename | MatchKind::Filename);
    let (names, rest): (Vec<SearchHit>, Vec<SearchHit>) = keyword.into_iter().partition(is_name);
    let name_ids: std::collections::HashSet<FileId> = names.iter().map(|h| h.file_id).collect();

    // file -> (hit, fused score, keyword rank, semantic rank)
    let mut pool: HashMap<FileId, (SearchHit, f32, usize, usize)> = HashMap::new();
    for (i, h) in rest.into_iter().enumerate() {
        let s = 1.0 / (RRF_K + i as f32 + 1.0);
        pool.entry(h.file_id).or_insert((h, s, i, usize::MAX));
    }
    for (i, h) in semantic.into_iter().enumerate() {
        if name_ids.contains(&h.file_id) {
            continue;
        }
        let s = 1.0 / (RRF_K + i as f32 + 1.0);
        pool.entry(h.file_id)
            .and_modify(|e| {
                e.1 += s;
                e.3 = e.3.min(i);
            })
            .or_insert((h, s, usize::MAX, i));
    }
    let mut fused: Vec<_> = pool.into_values().collect();
    fused.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
            .then(a.0.file_id.0.cmp(&b.0.file_id.0))
    });

    let n = names.len();
    let mut out = names;
    for (i, h) in out.iter_mut().enumerate() {
        h.score = 1.0 - i as f32 / (n as f32 + 1.0) * 0.1;
    }
    out.extend(fused.into_iter().map(|(mut h, s, _, _)| {
        h.score = s;
        h
    }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use trantor_domain::{FileState, RootId};

    fn hit(id: i64, kind: MatchKind) -> SearchHit {
        SearchHit {
            detected_type: None,
            file_id: FileId(id),
            root_id: RootId(1),
            path: PathBuf::from(format!("/f{id}")),
            display_path: format!("f{id}"),
            file_name: format!("f{id}"),
            modified_at: None,
            size_bytes: 0,
            state: FileState::Present,
            match_kind: kind,
            score: 0.0,
            chunk_id: None,
            excerpt: None,
            provenance: None,
        }
    }

    fn ids(v: &[SearchHit]) -> Vec<i64> {
        v.iter().map(|h| h.file_id.0).collect()
    }

    #[test]
    fn names_first_then_fused_and_deduplicated() {
        let kw = vec![
            hit(1, MatchKind::ExactFilename),
            hit(2, MatchKind::Filename),
            hit(3, MatchKind::Content),
            hit(4, MatchKind::Content),
            hit(5, MatchKind::Path),
        ];
        let sem = vec![
            hit(4, MatchKind::Semantic),
            hit(6, MatchKind::Semantic),
            hit(1, MatchKind::Semantic),
        ];
        let out = fuse(kw, sem);
        // 4 is found both ways, so it beats 3; 1 stays a name hit only.
        assert_eq!(ids(&out), vec![1, 2, 4, 3, 6, 5]);
        assert_eq!(out[2].match_kind, MatchKind::Content, "keyword hit kept");
        assert_eq!(out[4].match_kind, MatchKind::Semantic);
        assert!(out.windows(2).skip(2).all(|w| w[0].score >= w[1].score));
    }

    #[test]
    fn deterministic_and_empty_safe() {
        assert!(fuse(vec![], vec![]).is_empty());
        let a = fuse(
            vec![hit(3, MatchKind::Content)],
            vec![hit(9, MatchKind::Semantic)],
        );
        let b = fuse(
            vec![hit(3, MatchKind::Content)],
            vec![hit(9, MatchKind::Semantic)],
        );
        assert_eq!(ids(&a), ids(&b));
        assert_eq!(ids(&a), vec![3, 9]);
    }
}
