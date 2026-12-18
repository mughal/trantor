//! Deterministic desktop filters. Never send a search to a language model.
use crate::{TextOptions, overview::request_for};
use time::{Date, Month, OffsetDateTime};
use trantor_domain::{RootId, SearchRequest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPlan {
    pub request: SearchRequest,
    pub options: TextOptions,
    pub labels: Vec<String>,
}

impl SearchPlan {
    pub fn literal(query: &str, roots: &[RootId]) -> Self {
        Self {
            request: request_for(query, roots),
            options: TextOptions::default(),
            labels: Vec::new(),
        }
    }

    pub fn parse(query: &str, roots: &[RootId], options: TextOptions, now: OffsetDateTime) -> Self {
        let mut plan = Self::literal(query, roots);
        plan.options = options;
        let mut text = query.trim();
        let lower = text.to_ascii_lowercase();
        let kinds: &[(&str, &[&str])] = &[
            ("excel files", &["xls", "xlsx", "xlsm", "xlsb"]),
            ("spreadsheets", crate::FileCategory::Sheets.extensions()),
            ("word documents", &["doc", "docx", "docm"]),
            ("pdf files", &["pdf"]),
            ("pdfs", &["pdf"]),
            ("text files", &["txt"]),
            ("images", crate::FileCategory::Images.extensions()),
            ("photos", crate::FileCategory::Images.extensions()),
        ];
        let mut prefix_len = 0;
        for &(prefix, extensions) in kinds {
            if let Some(rest) = lower.strip_prefix(prefix)
                && (rest.is_empty()
                    || rest.starts_with(" about ")
                    || rest.starts_with(" modified "))
            {
                plan.request.filters.extensions =
                    extensions.iter().map(|&e| e.to_owned()).collect();
                plan.labels.push(prefix.to_owned());
                prefix_len = prefix.len();
                break;
            }
        }
        for when in [
            "today",
            "yesterday",
            "this month",
            "last month",
            "this year",
            "last year",
        ] {
            let suffix = format!(" modified {when}");
            if lower.ends_with(&suffix) {
                let day = now.date();
                let month = day.replace_day(1).expect("first day");
                let year =
                    Date::from_calendar_date(day.year(), Month::January, 1).expect("new year");
                let (start, end) = match when {
                    "today" => (day, day.next_day().expect("tomorrow")),
                    "yesterday" => (day.previous_day().expect("yesterday"), day),
                    "last month" => (
                        month
                            .previous_day()
                            .expect("last month")
                            .replace_day(1)
                            .expect("first day"),
                        month,
                    ),
                    "this month" => (
                        month,
                        (month + time::Duration::days(32))
                            .replace_day(1)
                            .expect("first day"),
                    ),
                    "last year" => (year.replace_year(day.year() - 1).expect("last year"), year),
                    _ => (year, year.replace_year(day.year() + 1).expect("next year")),
                };
                let midnight = |d: Date| d.midnight().assume_offset(now.offset());
                plan.request.filters.modified_after = Some(midnight(start));
                plan.request.filters.modified_before =
                    Some(midnight(end) - time::Duration::nanoseconds(1));
                plan.labels.push(format!("modified {when}"));
                text = text[..text.len() - suffix.len()].trim_end();
                if prefix_len == 0 && text.eq_ignore_ascii_case("files") {
                    text = "";
                }
                break;
            }
        }
        if prefix_len > 0 {
            text = text[prefix_len..].trim_start();
            if text.to_ascii_lowercase().starts_with("about ") {
                text = text[6..].trim_start();
            }
        }
        plan.request.query = text.to_owned();
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn january_filters_use_local_midnight_and_keep_query_spelling() {
        let now = time::macros::datetime!(2026-01-04 13:00 +05:00);
        let p = SearchPlan::parse(
            "Excel files about Q4 Salaries modified last month",
            &[RootId(3)],
            TextOptions::default(),
            now,
        );
        assert_eq!(p.request.query, "Q4 Salaries");
        let f = p.request.filters;
        assert!(f.extensions.iter().any(|s| s == "xlsx"));
        assert_eq!(f.roots, [RootId(3)]);
        assert_eq!(
            f.modified_after,
            Some(time::macros::datetime!(2025-12-01 0:00 +05:00))
        );
        assert_eq!(
            f.modified_before.expect("end") + time::Duration::nanoseconds(1),
            time::macros::datetime!(2026-01-01 0:00 +05:00)
        );
        assert!(
            SearchPlan::parse(
                "PDF files modified yesterday",
                &[],
                TextOptions::default(),
                now
            )
            .request
            .query
            .is_empty()
        );
        let untouched = "We discussed Excel files about marketing";
        assert_eq!(
            SearchPlan::parse(untouched, &[], TextOptions::default(), now)
                .request
                .query,
            untouched
        );
    }
}
