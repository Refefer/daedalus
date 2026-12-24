//! Whether the servers and models in the settings work: what's wrong with each of the assistant's
//! parts, learned from real requests and from asking servers which models they have, in words for
//! the screen.

use serde_json::Value;

/// What a model is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Chat,
    Checks,
    SpeechToText,
    TextToSpeech,
}

impl Part {
    pub const ALL: [Self; 4] = [Self::Chat, Self::Checks, Self::SpeechToText, Self::TextToSpeech];

    /// As the web page's settings call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chat => "Chat model",
            Self::Checks => "Quick checks",
            Self::SpeechToText => "Speech to text",
            Self::TextToSpeech => "Text to speech",
        }
    }

    /// What doesn't work without it.
    fn without(self) -> &'static str {
        match self {
            Self::Chat => "No answers, and notes can't be written.",
            Self::Checks => "Web pages and searches are blocked, and talk nearby may be answered.",
            Self::SpeechToText => "It can't understand speech, and notes can't be transcribed.",
            Self::TextToSpeech => "Answers aren't spoken.",
        }
    }
}

/// Why a part doesn't work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No model is chosen for it.
    NotSet,
    NoAnswer { server: String },
    KeyRefused { server: String },
    ModelMissing { server: String, model: String },
    /// The server has trouble of its own, or a limit was reached.
    Failing { server: String, status: u16 },
}

impl Problem {
    /// What an error status says about the settings or the server; `None` when it's about that
    /// one request (too long, a field it doesn't take).
    pub fn from_status(status: u16, server: &str, model: &str) -> Option<Self> {
        let server = server.to_owned();
        match status {
            401 | 403 => Some(Self::KeyRefused { server }),
            404 => Some(Self::ModelMissing { server, model: model.to_owned() }),
            408 | 429 | 500.. => Some(Self::Failing { server, status }),
            _ => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::NotSet => "no model is chosen".into(),
            Self::NoAnswer { server } => format!("{server} doesn't answer"),
            Self::KeyRefused { server } => format!("{server} refused the key"),
            Self::ModelMissing { server, model } if model.is_empty() => format!("{server} has no such service"),
            Self::ModelMissing { server, model } => format!("{server} has no model \"{model}\""),
            Self::Failing { server, status: 429 } => format!("{server} says the limit is reached"),
            Self::Failing { server, status } => format!("{server} is failing (error {status})"),
        }
    }
}

/// Whether a server's `GET /models` answer has `model`; `None` when it isn't such a list.
pub fn lists_model(answer: &str, model: &str) -> Option<bool> {
    let answer: Value = serde_json::from_str(answer).ok()?;
    let ids: Vec<&str> = answer.get("data")?.as_array()?.iter().filter_map(|m| m.get("id")?.as_str()).collect();
    (!ids.is_empty()).then(|| ids.contains(&model))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Unknown,
    /// A real request worked, so a list of models without this one is no reason to complain
    /// (servers may take names they don't list).
    Works,
    /// `asked`: a real request said so, rather than a look at the server.
    Broken { problem: Problem, asked: bool },
}

/// What's known of each part. Each change says whether the problems changed.
#[derive(Debug, Default)]
pub struct Health([State; 4]);

impl Health {
    fn set(&mut self, part: Part, state: State) -> bool {
        let before = self.problem(part).cloned();
        self.0[part as usize] = state;
        self.problem(part) != before.as_ref()
    }

    pub fn problem(&self, part: Part) -> Option<&Problem> {
        match &self.0[part as usize] {
            State::Broken { problem, .. } => Some(problem),
            _ => None,
        }
    }

    /// The part's settings changed: nothing is known of it.
    pub fn forget(&mut self, part: Part) -> bool {
        self.set(part, State::Unknown)
    }

    /// A real request worked, or failed.
    pub fn asked(&mut self, part: Part, outcome: Result<(), Problem>) -> bool {
        self.set(part, match outcome {
            Ok(()) => State::Works,
            Err(problem) => State::Broken { problem, asked: true },
        })
    }

    /// A look at the part's server found this.
    pub fn looked(&mut self, part: Part, outcome: Result<(), Problem>) -> bool {
        let state = match (&self.0[part as usize], outcome) {
            // Not every server wants the key for its list of models.
            (State::Broken { problem: Problem::KeyRefused { .. }, asked: true }, Ok(())) => return false,
            (State::Works, Ok(()) | Err(Problem::ModelMissing { .. })) => return false,
            (_, Ok(())) => State::Unknown,
            (_, Err(problem)) => State::Broken { problem, asked: false },
        };
        self.set(part, state)
    }

    pub fn any(&self) -> bool {
        Part::ALL.into_iter().any(|p| self.problem(p).is_some())
    }

    /// The problems for the screen: "Quick checks: lan has no model "x"", and what that breaks.
    pub fn lines(&self) -> Vec<(String, String)> {
        Part::ALL
            .into_iter()
            .filter_map(|p| Some((format!("{}: {}", p.name(), self.problem(p)?.text()), p.without().to_owned())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing() -> Problem {
        Problem::from_status(404, "lan", "qwen").unwrap()
    }

    #[test]
    fn statuses_about_one_request_are_no_problem() {
        for status in [400, 413, 415, 422] {
            assert_eq!(Problem::from_status(status, "lan", "m"), None, "{status}");
        }
        assert!(matches!(Problem::from_status(401, "lan", "m"), Some(Problem::KeyRefused { .. })));
        assert!(matches!(Problem::from_status(503, "lan", "m"), Some(Problem::Failing { status: 503, .. })));
    }

    #[test]
    fn lists_of_models() {
        let list = r#"{"data":[{"id":"gemma"},{"id":"parakeet"}]}"#;
        assert_eq!(lists_model(list, "gemma"), Some(true));
        assert_eq!(lists_model(list, "qwen"), Some(false));
        assert_eq!(lists_model(r#"{"data":[]}"#, "qwen"), None);
        assert_eq!(lists_model("<html>", "qwen"), None);
    }

    #[test]
    fn a_problem_shows_until_the_part_works() {
        let mut health = Health::default();
        assert!(health.asked(Part::Checks, Err(missing())));
        assert!(!health.asked(Part::Checks, Err(missing())), "the same problem again is no news");
        assert_eq!(health.lines()[0].0, "Quick checks: lan has no model \"qwen\"");
        assert!(health.asked(Part::Checks, Ok(())));
        assert!(!health.any());
    }

    #[test]
    fn a_look_at_the_server_never_overrules_a_request() {
        let mut health = Health::default();
        health.asked(Part::Chat, Ok(()));
        assert!(!health.looked(Part::Chat, Err(missing())), "it answers under a name it doesn't list");
        assert!(health.looked(Part::Chat, Err(Problem::NoAnswer { server: "lan".into() })));
        assert!(health.looked(Part::Chat, Ok(())), "it's back");
        health.asked(Part::Chat, Err(Problem::KeyRefused { server: "lan".into() }));
        assert!(!health.looked(Part::Chat, Ok(())), "its list needs no key");
        assert!(health.forget(Part::Chat));
    }
}
