//! Transient comparison keys only. Never change path identity or stored text.
use crate::{Store, to_err};
use rusqlite::{Connection, functions::FunctionFlags};
use trantor_domain::{CancelToken, SearchRequest, TrantorResult};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextOptions {
    pub ignore_accents: bool,
    pub flexible_spaces: bool,
    pub match_case: bool,
}

impl TextOptions {
    #[must_use]
    pub fn key(self, text: &str) -> String {
        if text.is_ascii() && !self.flexible_spaces {
            return if self.match_case {
                text.to_owned()
            } else {
                text.to_ascii_lowercase()
            };
        }
        let mut key = if self.match_case {
            text.to_owned()
        } else {
            unicase::UniCase::new(text).to_folded_case()
        };
        if self.ignore_accents && !key.is_ascii() {
            // Remove marks on Latin letters only. Vowel signs in other
            // scripts can carry essential meaning.
            let mut latin = false;
            key = key
                .nfd()
                .filter(|&c| {
                    if is_combining_mark(c) {
                        return !latin;
                    }
                    latin = c.is_ascii_alphabetic() || matches!(c, 'À'..='ɏ');
                    true
                })
                .collect();
        }
        if self.flexible_spaces {
            key = key.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        key
    }

    /// Translate non-overlapping folded matches back to original UTF-8 byte ranges.
    pub fn ranges(self, text: &str, needle: &str) -> Vec<std::ops::Range<usize>> {
        if needle.is_empty() {
            return vec![];
        }
        let key = self.key(text);
        let mut hits = key
            .match_indices(needle)
            .map(|(pos, _)| pos..pos + needle.len())
            .peekable();
        if hits.peek().is_none() {
            return vec![];
        }
        if text.is_ascii() && !self.flexible_spaces {
            return hits.collect();
        }
        let mut out = Vec::new();
        let mut bytes = 0;
        let mut space = true;
        let mut latin = false;
        let mut start = None;
        for (i, c) in text.char_indices() {
            if self.flexible_spaces && c.is_whitespace() {
                if space {
                    continue;
                }
                space = true;
            } else {
                space = false;
            }
            if is_combining_mark(c) {
                if self.ignore_accents && latin {
                    continue;
                }
            } else {
                latin = c.is_ascii_alphabetic() || matches!(c, 'À'..='ɏ');
            }
            bytes += if c.is_ascii() || space {
                1
            } else {
                self.key(c.encode_utf8(&mut [0; 4])).len()
            };
            while let Some(hit) = hits.peek() {
                if bytes <= hit.start {
                    break;
                }
                let left = *start.get_or_insert(i);
                if bytes < hit.end {
                    break;
                }
                out.push(left..i + c.len_utf8());
                hits.next();
                start = None;
            }
            if hits.peek().is_none() {
                break;
            }
        }
        out
    }

    pub(crate) fn excerpt(self, text: &str, needle: &str) -> String {
        let Some(std::ops::Range { start, end }) = self.ranges(text, needle).into_iter().next()
        else {
            return String::new();
        };
        let left = text[..start]
            .char_indices()
            .rev()
            .nth(31)
            .map_or(0, |(i, _)| i);
        let right = text[end..]
            .char_indices()
            .nth(64)
            .map_or(text.len(), |(i, _)| i + end);
        text[left..right].to_owned()
    }
}

pub(crate) fn register(conn: &Connection) -> TrantorResult<()> {
    conn.create_scalar_function(
        "search_key",
        3,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| {
            let options = TextOptions {
                ignore_accents: ctx.get(1)?,
                match_case: ctx.get(2)?,
                flexible_spaces: false,
            };
            Ok(options.key(&ctx.get::<String>(0)?.replace('\\', "/")))
        },
    )
    .map_err(to_err)
}

// Exactly one insertion, deletion, substitution or adjacent transposition.
fn one_edit(a: &[char], b: &[char]) -> bool {
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let common = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[common..], &b[common..]);
    if a.len() > b.len() {
        return &a[1..] == b;
    }
    if b.len() > a.len() {
        return a == &b[1..];
    }
    !a.is_empty()
        && (a[1..] == b[1..] || (a.len() >= 2 && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..]))
}

impl Store {
    /// Single-word suggestions from eligible indexed files only. Bounded
    /// work on a miss, with file names considered before document text.
    pub fn spelling_hint(
        &self,
        req: &SearchRequest,
        options: TextOptions,
        cancel: &CancelToken,
    ) -> TrantorResult<Option<String>> {
        let word = req.query.trim();
        if !(4..=40).contains(&word.chars().count()) || !word.chars().all(char::is_alphabetic) {
            return Ok(None);
        }
        let needle: Vec<_> = options.key(word).chars().collect();
        let q = crate::search::build(req)?;
        self.read(|conn| {
            let mut left = 50000usize;
            let mut best = None;
            let mut popularity = std::collections::BTreeMap::new();
            for (text,join) in [("f.name",""), ("c.text","JOIN extraction_runs er ON er.file_id=f.id JOIN chunks c ON c.extraction_run_id=er.id")] {
                let sql = format!("SELECT {text} FROM files f JOIN roots r ON r.id=f.root_id {join} WHERE {} LIMIT 20000",q.filter_sql);
                let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(&q.filter_params)).map_err(to_err)?;
                while let Some(row) = rows.next().map_err(to_err)? {
                    cancel.check()?;
                    let value:String = row.get(0).map_err(to_err)?;
                    for token in value.split(|c:char| !c.is_alphabetic()).filter(|s| !s.is_empty()) {
                        if left == 0 {return Ok(best.map(|(_,w)| w));}
                        left -= 1;
                        if token.len() > 168 {continue;}
                        let candidate = options.key(token);
                        if one_edit(&needle, &candidate.chars().collect::<Vec<_>>()) {
                            let count = popularity.entry(candidate).or_insert(0usize);
                            *count += 1;
                            if best.as_ref().is_none_or(|(n,_)| *n < *count) {best = Some((*count,token.to_owned()));}
                        }
                    }
                }
            }
            Ok(best.map(|(_,w)| w))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_are_bounded() {
        for (a, b, expected) in [
            ("reciept", "receipt", true),
            ("file", "files", true),
            ("files", "file", true),
            ("sale", "safe", true),
            ("sale", "sale", false),
            ("file", "find", false),
        ] {
            assert_eq!(
                one_edit(
                    &a.chars().collect::<Vec<_>>(),
                    &b.chars().collect::<Vec<_>>()
                ),
                expected
            );
        }
    }
}
