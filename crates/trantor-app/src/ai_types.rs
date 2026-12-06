//! Types and wording for the optional AI service, shared by the desktop
//! and the CLI. Compiled in every build so the UI can say "not available"
//! when the `llm` feature is off.

use std::path::PathBuf;
use trantor_domain::{FileId, Timestamp};

/// Settings typed by the user. `api_key` may be empty (local servers).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

impl std::fmt::Debug for AiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    ""
                } else {
                    "<hidden>"
                },
            )
            .finish()
    }
}

/// Result of the last connection test.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AiTest {
    #[default]
    Idle,
    Running,
    /// The service answered; the reply is shown.
    Passed(String),
    Failed(String),
}

/// One file sent with a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiSource {
    /// Citation number, 1-based.
    pub n: usize,
    pub file_id: FileId,
    pub path: PathBuf,
    pub file_name: String,
    /// "page 3", "sheet Budget"...
    pub location: Option<String>,
    /// The text that was sent (excerpt and/or summary).
    pub sent_text: String,
}

/// An answer from the AI service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiAnswer {
    pub question: String,
    /// Model output: untrusted text, shown as text only.
    pub text: String,
    /// What was sent, numbered as the answer cites it. Empty when nothing
    /// relevant was found locally (and so nothing was sent).
    pub sources: Vec<AiSource>,
    /// Source numbers the answer cites, in order of first use.
    pub cited: Vec<usize>,
    /// Numbers the answer cites that were never sent (made up).
    pub invalid_citations: Vec<usize>,
    /// Service the excerpts went to.
    pub host: String,
}

/// State of the question box.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AiAnswerState {
    #[default]
    Idle,
    Working {
        question: String,
    },
    Done(AiAnswer),
    Failed {
        question: String,
        message: String,
    },
}

/// What the settings screen, footer and preview pane show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiStatus {
    /// AI features are compiled into this build.
    pub available: bool,
    /// Settings are saved; summaries and questions are on.
    pub configured: bool,
    pub base_url: String,
    pub model: String,
    /// Host name the content goes to.
    pub host: String,
    /// "an internet service", "on your private network", "on this computer".
    pub where_label: String,
    pub has_key: bool,
    /// Where the key is kept ("stored in Windows Credential Manager").
    pub key_storage: String,
    pub test: AiTest,
    pub paused: bool,
    /// Summaries written, failed and still to do.
    pub done: u64,
    pub failed: u64,
    pub pending: u64,
    /// File being summarised now.
    pub working_on: Option<String>,
    /// Service problem; summaries wait and retry by themselves.
    pub problem: Option<String>,
    /// The model refused pictures this session; pictures are skipped.
    pub pictures_skipped: bool,
    pub answer: AiAnswerState,
}

/// AI summary of one file (preview pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSummary {
    /// The summary, or `None` if it could not be written.
    pub text: Option<String>,
    /// Why it could not be written.
    pub problem: Option<String>,
    pub model: String,
    /// Service it was sent to.
    pub host: String,
    pub written_at: Option<Timestamp>,
    /// False when the file changed since; a new one is on its way.
    pub current: bool,
}

/// User-facing wording about the AI service, one place for desktop and
/// CLI. The privacy lines are deliberately blunt: whoever runs the service
/// can read what is sent.
pub mod ai_copy {
    pub const TITLE: &str = "AI assistant (optional)";
    pub const PITCH: &str = "Connect an AI service that speaks the OpenAI API (OpenAI, \
Azure OpenAI, a company server running vLLM, or Ollama/LM Studio on this computer). \
Trantor then writes a short summary of each document, PDF, spreadsheet and picture, \
shows it in the preview and lets you search it, and can answer questions about your files \
with \"Ask AI\".";
    pub const PRIVACY: &str = "Privacy: to write a summary, Trantor sends the file's text \
(or a small copy of the picture) to the service. To answer a question it sends the few \
passages it found. Whoever runs that service can read everything that is sent. Searching \
by name, by words and by meaning never uses it and stays on this computer.";
    pub const TEST_FIRST: &str = "Test the connection first. Testing sends one short \
\"reply OK\" message and none of your files.";
    pub const SAVE_BUTTON: &str = "Save and start summarising";
    pub const KEY_HINT: &str = "Leave empty for a local server that needs no key.";

    /// Shown next to a summary.
    #[must_use]
    pub fn summary_notice(host: &str) -> String {
        format!(
            "Written by AI. To write it, this file's content was sent to {host}, which can read it."
        )
    }

    /// Shown with an answer.
    #[must_use]
    pub fn answer_notice(host: &str, passages: usize, files: usize) -> String {
        if passages == 0 {
            return "Nothing was sent: none of your indexed files matched the question.".into();
        }
        format!(
            "{passages} passage{} from {files} file{} {} sent to {host}, which can read them.",
            if passages == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" },
            if passages == 1 { "was" } else { "were" }
        )
    }

    /// Tooltip of the Ask AI button.
    #[must_use]
    pub fn ask_tooltip(host: &str) -> String {
        format!(
            "Finds the best passages in your files on this computer, then sends only those \
             passages and your question to {host} for an answer. {host} can read what is sent."
        )
    }
}
