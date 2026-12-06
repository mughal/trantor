//! GUI-independent view model. All behaviour lives here so it can be tested
//! without opening a window; the egui layer only renders and forwards input.

use trantor_app::{AppCommands, IndexHealth};
use trantor_domain::{SearchHit, SearchMode, SearchRequest};

#[derive(Debug)]
pub struct DesktopState<A: AppCommands> {
    app: A,
    pub query: String,
    pub results: Vec<SearchHit>,
    pub selected: Option<usize>,
    pub status_line: String,
    pub error: Option<String>,
    pub health: IndexHealth,
}

impl<A: AppCommands> DesktopState<A> {
    pub fn new(app: A) -> Self {
        let mut s = Self {
            app,
            query: String::new(),
            results: Vec::new(),
            selected: None,
            status_line: String::new(),
            error: None,
            health: IndexHealth::default(),
        };
        s.refresh_health();
        s
    }

    pub fn app(&self) -> &A {
        &self.app
    }

    pub fn refresh_health(&mut self) {
        match self.app.index_health() {
            Ok(h) => self.health = h,
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// Run the current query. An empty query clears results without error.
    pub fn run_search(&mut self) {
        self.error = None;
        if self.query.trim().is_empty() {
            self.results.clear();
            self.selected = None;
            self.status_line.clear();
            return;
        }
        let mut req = SearchRequest::new(self.query.clone());
        req.mode = SearchMode::Filename;
        match self.app.search(&req) {
            Ok(page) => {
                self.status_line = format!(
                    "{} result(s){}",
                    page.total.unwrap_or(page.hits.len() as u64),
                    if page.index_incomplete {
                        " (index incomplete)"
                    } else {
                        ""
                    }
                );
                self.results = page.hits;
                self.selected = (!self.results.is_empty()).then_some(0);
            }
            Err(e) => {
                self.results.clear();
                self.selected = None;
                self.error = Some(e.to_string());
            }
        }
    }

    pub fn select_next(&mut self) {
        if self.results.is_empty() {
            return;
        }
        self.selected = Some(
            self.selected
                .map_or(0, |i| (i + 1).min(self.results.len() - 1)),
        );
    }

    pub fn select_prev(&mut self) {
        if self.results.is_empty() {
            return;
        }
        self.selected = Some(self.selected.map_or(0, |i| i.saturating_sub(1)));
    }

    /// Esc: clear the query and results.
    pub fn cancel(&mut self) {
        self.query.clear();
        self.run_search();
    }

    pub fn toggle_pause(&mut self) {
        let r = if self.app.is_paused() {
            self.app.resume_indexing()
        } else {
            self.app.pause_indexing()
        };
        if let Err(e) = r {
            self.error = Some(e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trantor_app::MockApp;

    #[test]
    fn search_selects_first_result_and_keyboard_moves() {
        let mut s = DesktopState::new(MockApp::with_sample_data());
        s.query = "budget".into();
        s.run_search();
        assert_eq!(s.results.len(), 2);
        assert_eq!(s.selected, Some(0));
        s.select_next();
        s.select_next();
        assert_eq!(s.selected, Some(1), "clamped at end");
        s.select_prev();
        s.select_prev();
        assert_eq!(s.selected, Some(0), "clamped at start");
        assert!(s.status_line.contains("index incomplete"));
    }

    #[test]
    fn empty_query_clears_without_error() {
        let mut s = DesktopState::new(MockApp::with_sample_data());
        s.query = "budget".into();
        s.run_search();
        s.cancel();
        assert!(s.results.is_empty());
        assert!(s.error.is_none());
        assert_eq!(s.selected, None);
    }

    #[test]
    fn toggle_pause_round_trips() {
        let mut s = DesktopState::new(MockApp::with_sample_data());
        s.toggle_pause();
        assert!(s.app().is_paused());
        s.toggle_pause();
        assert!(!s.app().is_paused());
    }

    #[test]
    fn health_is_loaded_on_start() {
        let s = DesktopState::new(MockApp::with_sample_data());
        assert!(s.health.files_known > 0);
    }
}
