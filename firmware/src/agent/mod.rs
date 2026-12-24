//! The conversation agent: one thread that owns the conversation.
//!
//! A wake word (or the microphone button) opens a session: the speech thread listens and hands
//! over each utterance. A turn transcribes it, streams a chat completion (running tool calls),
//! and speaks the reply sentence by sentence, each sentence's audio requested while the previous
//! one plays. A reply is followed by listening for more, until `assistant.listen_for` passes
//! without speech (said on screen, and out loud with `assistant.say_idle`). With
//! `assistant.after_answer` that can be only after a reply that asked the user something
//! (`voice_core::checks::asks_question`), or never; the microphone then
//! closes until the wake word or the button, as it does when the user says goodbye
//! (`end_conversation`) or taps stop. Speech heard after a reply comes without the wake word, so
//! a quick check (`crate::checker`) first asks whether it was meant for the assistant (people
//! talk to each other, TVs talk); if not, the conversation closes silently. With a limit set,
//! after `assistant.follow_ups` answered follow-ups it closes too; a reply that asked the user
//! something (`voice_core::checks::asks_question`) waits for the answer, up to `QUESTION_GRACE`
//! more. The view the agent shows stays open until the user closes it ([`Request::SceneDismissed`]) or
//! the agent replaces or clears it.
//!
//! Interrupting doesn't wait for the agent thread: [`send`] cancels the running turn and
//! flushes playback itself, so a wake word or a tap stops the voice at once.

pub(crate) mod api;
pub(crate) mod http;
mod prepare;
pub(crate) mod tools;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use esp_idf_svc::hal::cpu::Core;
use serde_json::json;
use voice_core::audio::Piece;
use voice_core::chat::{ChatStream, History, Message, Role, ToolCall, build_request_with, take_narration};
use voice_core::checks::{Check, asks_question};
use voice_core::prompt::{DEFAULT_SYSTEM_PROMPT, NARRATION_GUIDE, listening_guide, time_line};
use voice_core::scene::{Scene, ToolAction};
use voice_core::settings::{AfterAnswer, Settings, WakeWord};
use voice_core::sse::SseParser;
use voice_core::text::{SentenceSplitter, ThinkFilter, clean_for_speech, is_noise};
use voice_core::tool_markup::{MarkupFilter, RETRY_NUDGE, recover};
use w7c_ui::{AssistantState, Dictation, Speaker, Talk, UiEvent, UiHandle};

use crate::audio::{Audio, Capture, Player, clips, set_capture, spool};
use crate::checker::Checker;
use self::prepare::ToolSet;
use crate::task::{Stack, spawn, stack_left};
use api::Api;

/// What other threads ask of the agent.
pub enum Request {
    /// The wake word: open a session, or interrupt and listen again.
    Wake,
    /// The microphone button: held (listen until let go), tapped (listen until a pause), or let
    /// go (send what was said).
    Talk(Talk),
    /// The stop button: end the turn and the session.
    Stop,
    SpeechStarted,
    /// A piece of the utterance being spoken is on the card (`crate::audio::spool`): transcribe
    /// it now, while the speaker goes on.
    SpeechPiece { generation: u32, piece: Piece },
    /// The speaker has paused, perhaps for good, and the utterance so far is on the card:
    /// transcribe it now, so that if that was all, the text is there when the pause is over.
    SpeechPause { generation: u32, pause: spool::Pause, piece: Piece },
    /// What sounded like speech was too short to be: listening goes on.
    SpeechDiscarded,
    Utterance(Heard),
    /// Typed or tapped text, handled like a transcript.
    Text(String),
    /// A widget's tool action, with the widget's value for `value_arg`.
    WidgetTool(ToolAction, Option<serde_json::Value>),
    /// Something the user did on screen, told to the model with the next message.
    Note(String),
    /// Speak this text outside any conversation: a live program's spoken notification, and the
    /// dev console's `/say` (the microphone hears it, which tests recording and the note taker
    /// without a person talking).
    Say(String),
    /// Listen for one phrase and add it as a list item or a list (the lists screen); no model,
    /// nothing spoken.
    Dictate(Dictation),
    /// The user closed the open view (✕).
    SceneDismissed,
    /// The user opened saved view `id` from the browse screen: it's the open view now.
    ViewOpened { id: u32, scene: Box<Scene> },
    /// The user saved the open view (the bookmark), if it's `scene` still.
    ViewSaved { id: u32, scene: Box<Scene> },
    /// The user deleted saved view `id`: an open copy of it is unsaved now.
    ViewDeleted(u32),
}

/// The view the agent has open on the screen: one scene, there until the user closes it or
/// another takes its place (the user can go to the home screen and back meanwhile).
pub(super) struct OpenView {
    pub scene: Scene,
    /// The saved view it is, unchanged since it was saved or opened.
    pub saved: Option<u32>,
}

/// How long dictation waits for speech to start.
const DICTATE_WAIT: Duration = Duration::from_secs(8);
/// Characters of a long utterance shown while it is being spoken (its end).
const TRANSCRIPT_TAIL: usize = 160;

/// The chat model refused a request with a picture in it (this boot): `screen_look` isn't offered.
static IMAGES_REFUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn images_refused() -> bool {
    IMAGES_REFUSED.load(Ordering::Relaxed)
}

/// Follow-ups past `assistant.follow_ups` allowed when the reply asked the user something: enough
/// to answer it, but a run of question-ending replies to room talk still closes.
const QUESTION_GRACE: u8 = 2;

/// How long a session listens without hearing speech.
/// How long to listen without speech before stopping (`assistant.listen_for`).
fn listen_for() -> Duration {
    Duration::from_secs(u64::from(crate::settings::current().assistant.listen_for.get()))
}
/// Someone speaking longer than the longest utterance: its end was missed, so listening may time
/// out again.
const SPEAKING_LIMIT: Duration = Duration::from_millis(spool::MAX_MS as u64 + 30_000);
/// After speaking, the microphone stays deaf this long (the room's echo).
const GUARD: Duration = Duration::from_millis(300);
const HISTORY_EXCHANGES: usize = 20;
/// Tool rounds per turn while writing a live program (drafts, test rounds, fixes).
const AUTHORING_TOOL_ROUNDS: usize = 12;
const HISTORY_TTL: Duration = Duration::from_secs(10 * 60);
/// Speech pushed to the player in pieces of about 100 ms.
const SPEECH_CHUNK: usize = 2400;
const MAX_NOTES: usize = 5;
/// Longest chat stream (events, not just text) accepted for one round.
const MAX_REPLY_BYTES: usize = 512 * 1024;

const LLM_ERROR_LINE: &str = "Sorry, I can't reach the language model right now.";
const NO_ANSWER_LINE: &str = "Sorry, I don't have an answer for that.";
const TOOL_LIMIT_LINE: &str = "Sorry, I couldn't finish that.";

static REQUESTS: OnceLock<Mutex<Sender<Request>>> = OnceLock::new();
static PLAYER: OnceLock<Player> = OnceLock::new();
/// A turn is running.
static BUSY: AtomicBool = AtomicBool::new(false);
/// The running turn should stop.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// A conversation turn is running (live programs wait for it).
pub fn busy() -> bool {
    BUSY.load(Ordering::Acquire)
}

fn cancelled() -> bool {
    CANCEL.load(Ordering::Acquire)
}

/// Sends a request to the agent. Wake and stop interrupt a running turn right away.
pub fn send(request: Request) {
    if BUSY.load(Ordering::Acquire) {
        match request {
            Request::Wake => interrupt(Capture::Listening),
            Request::Talk(Talk::Hold) => interrupt(Capture::Held),
            Request::Stop => interrupt(Capture::Off),
            _ => {}
        }
    }
    match REQUESTS.get() {
        Some(tx) => {
            tx.lock().expect("agent channel").send(request).ok();
        }
        None => log::warn!("agent not running"),
    }
}

/// Stops the running turn: silence now, then listen again or close. A stop after a wake-word
/// interrupt still closes the conversation.
/// Stops the running turn, then listens (`Listening`: the wake word, with the chime; `Held`: the
/// microphone button, held) or stops (`Off`).
fn interrupt(to: Capture) {
    if cancelled() && to != Capture::Off {
        return;
    }
    log::info!(
        "interrupted ({})",
        match to {
            Capture::Listening => "wake word",
            Capture::Held => "microphone held",
            Capture::Off | Capture::Busy => "stop",
        }
    );
    CANCEL.store(true, Ordering::Release);
    if let Some(player) = PLAYER.get() {
        player.flush();
        if to == Capture::Listening {
            player.play(clips::chime());
        }
    }
    let listen = matches!(to, Capture::Listening | Capture::Held);
    set_capture(if listen { to } else { Capture::Off });
    UiHandle.send(UiEvent::Assistant(if listen { AssistantState::Listening } else { AssistantState::Idle }));
}

#[cfg(feature = "perf")]
pub use prepare::make_for_perf;

pub fn start(audio: Audio) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    REQUESTS.set(Mutex::new(tx)).map_err(|_| anyhow!("agent started twice"))?;
    PLAYER.set(audio.player().clone()).ok();
    prepare::begin();
    spawn(c"agent", Core::Core0, 4, Stack::Psram(48 * 1024), move || {
        crate::alloc::prefer_psram();
        Agent::new(audio).run(rx);
    })?;
    Ok(())
}

/// A finished utterance.
pub enum Heard {
    /// Collected in memory (no card).
    Samples(Vec<i16>),
    /// On the card (`crate::audio::spool`): its pieces came as `Request::SpeechPiece`, and this
    /// is the rest. `ms` is how long it was, `lost_ms` how much never reached the card, and `ok`
    /// false if writing it failed.
    /// `speech_end` is the sample the last speech ended at.
    Spooled { generation: u32, last: Option<Piece>, speech_end: u64, ms: u32, lost_ms: u32, ok: bool },
}

/// The pieces of a spooled utterance transcribed so far (`None`: failed, tried again at the end).
#[derive(Default)]
struct Monologue {
    generation: u32,
    pieces: Vec<(Piece, Option<String>)>,
    /// What came after them, as far as the last pause.
    early: Option<(Piece, String)>,
}

impl Monologue {
    fn new(generation: u32) -> Self {
        Self { generation, ..Self::default() }
    }

    /// The text of `last` if it was transcribed during the pause that turned out to be the end:
    /// nothing was said after it.
    fn heard_early(&mut self, last: Piece, speech_end: u64) -> Option<String> {
        let (piece, text) = self.early.take()?;
        let whole = piece.start == last.start && piece.start + piece.len as u64 >= speech_end;
        if !whole {
            log::info!("something was heard after the pause: transcribing all of it");
        }
        whole.then_some(text)
    }

    /// The text so far, a failed piece as "[…]".
    fn text(&self) -> String {
        let parts = self.pieces.iter().map(|(_, text)| text.as_deref().map_or("[…]", str::trim)).filter(|t| !t.is_empty());
        parts.collect::<Vec<_>>().join(" ")
    }
}

/// What came of transcribing an utterance.
enum Hearing {
    Text { text: String, pieces: usize, audio_ms: u32, lost_ms: u32 },
    Cancelled,
    /// `detail` for the log; `message` for the screen.
    Failed { detail: String, message: String },
}

enum Input {
    Speech(Heard),
    Text(String),
}

/// How a turn ended.
#[derive(Default)]
struct Outcome {
    /// Close the conversation: the user is done, or the speech wasn't meant for the assistant.
    close: bool,
    /// The model answered (in words or with tools), so the next utterance is a follow-up.
    answered: bool,
    /// The endpoint failed in a way speech can't report: shown on screen instead.
    error: Option<String>,
}

struct Agent {
    audio: Audio,
    ui: UiHandle,
    history: History,
    session: bool,
    /// The next utterance follows the wake word (or a tap), rather than a reply.
    addressed: bool,
    /// Utterances answered since the wake word.
    follow_ups: u8,
    /// What the assistant last said, for the follow-up check.
    last_reply: String,
    /// Pages read with `web_fetch` this turn.
    fetches: u8,
    /// Searches made with `web_search` this turn.
    searches: u8,
    /// The tools offered to the model this turn.
    tools: Arc<ToolSet>,
    /// Writing a live program with the user (`live_start`): the authoring guide is in the prompt,
    /// more tool rounds are allowed, and follow-ups aren't capped (still checked). It ends when the
    /// test round is approved or dismissed, or the conversation closes.
    authoring: bool,
    last_activity: Instant,
    /// Someone is speaking, since when: listening doesn't time out until the utterance ends.
    speaking: Option<Instant>,
    monologue: Monologue,
    /// Waiting for a phrase to dictate, since when.
    dictation: Option<(Dictation, Instant)>,
    notes: Vec<String>,
    /// The open view, if any.
    view: Option<OpenView>,
    home: Scene,
    /// Sentences actually queued for playback this turn.
    spoken: Vec<String>,
    turn_started: Instant,
    first_audio: bool,
    speech_failed: Option<String>,
}

impl Agent {
    fn new(audio: Audio) -> Self {
        Self {
            audio,
            ui: UiHandle,
            history: History::new(HISTORY_EXCHANGES, HISTORY_TTL),
            session: false,
            addressed: false,
            follow_ups: 0,
            last_reply: String::new(),
            fetches: 0,
            searches: 0,
            tools: Arc::default(),
            authoring: false,
            last_activity: Instant::now(),
            speaking: None,
            monologue: Monologue::default(),
            dictation: None,
            notes: Vec::new(),
            view: None,
            home: crate::settings::home().unwrap_or_else(Scene::default_home),
            spoken: Vec::new(),
            turn_started: Instant::now(),
            first_audio: false,
            speech_failed: None,
        }
    }

    fn player(&self) -> &Player {
        self.audio.player()
    }

    fn run(mut self, requests: Receiver<Request>) {
        loop {
            let listening = self.session && crate::audio::capture_mode() == Capture::Listening;
            let timeout = match (&self.speaking, &self.dictation) {
                (Some(since), _) => SPEAKING_LIMIT.saturating_sub(since.elapsed()),
                (None, Some((_, since))) => DICTATE_WAIT.saturating_sub(since.elapsed()),
                (None, None) if listening => listen_for().saturating_sub(self.last_activity.elapsed()),
                // Idle: wake now and then to forget an expired conversation.
                (None, None) => HISTORY_TTL,
            };
            match requests.recv_timeout(timeout) {
                Ok(Request::Wake) => {
                    self.end_dictation(None);
                    self.open_session();
                }
                Ok(Request::Talk(talk)) => self.talk(talk),
                Ok(Request::Stop) => {
                    self.end_dictation(None);
                    self.close_session();
                }
                Ok(Request::SpeechStarted) => {
                    self.last_activity = Instant::now();
                    self.speaking = Some(Instant::now());
                    log::info!("hearing speech");
                    if self.dictation.is_none() {
                        self.get_ready();
                    }
                }
                Ok(Request::SpeechPiece { generation, piece }) => self.hear_piece(generation, piece),
                Ok(Request::SpeechPause { generation, pause, piece }) => self.hear_early(generation, pause, piece),
                // The button was let go with nothing said (Held to Busy dropped it).
                Ok(Request::SpeechDiscarded) if crate::audio::capture_mode() == Capture::Busy => {
                    self.speaking = None;
                    self.listen_or_wait();
                    self.ui.send(UiEvent::Line { speaker: Speaker::Notice, text: "Didn't hear anything.".into() });
                }
                Ok(Request::SpeechDiscarded) => {
                    // The quiet wait starts again from here.
                    self.speaking = None;
                    self.last_activity = Instant::now();
                    if let Some((_, since)) = self.dictation.as_mut() {
                        *since = Instant::now();
                    }
                }
                Ok(Request::Dictate(dictation)) => self.start_dictation(dictation),
                Ok(Request::Utterance(heard)) if self.dictation.is_some() => {
                    self.speaking = None;
                    self.dictate(heard);
                }
                Ok(Request::Utterance(heard)) => {
                    self.speaking = None;
                    self.turn(Input::Speech(heard));
                }
                Ok(Request::Text(text)) => {
                    if !self.session {
                        self.session = true;
                    }
                    self.turn(Input::Text(text));
                }
                Ok(Request::WidgetTool(action, value)) => self.widget_tool(action, value),
                Ok(Request::Note(note)) => {
                    if self.notes.len() < MAX_NOTES {
                        self.notes.push(note);
                    }
                }
                Ok(Request::Say(text)) => {
                    if let Some(api) = Api::new(&crate::settings::current()) {
                        let mut splitter = SentenceSplitter::default();
                        let mut sentences = splitter.push(&text);
                        sentences.extend(splitter.finish());
                        for sentence in sentences {
                            self.say(&api, &sentence);
                        }
                        self.player().wait_idle(Duration::from_secs(120));
                    }
                }
                // Talking at length isn't quiet: wait for the utterance to end.
                Err(RecvTimeoutError::Timeout) if self.still_speaking() => {}
                Err(RecvTimeoutError::Timeout)
                    if self.dictation.as_ref().is_some_and(|(_, since)| since.elapsed() >= DICTATE_WAIT) =>
                {
                    self.end_dictation(Some("Didn't hear anything.".into()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.history.expire(Instant::now());
                    let waited = listen_for();
                    if listening && self.last_activity.elapsed() >= waited {
                        log::info!("no speech for {} s; closing the conversation", waited.as_secs());
                        self.rest();
                        self.ui.send(UiEvent::Said {
                            speaker: Speaker::Notice,
                            text: format!(
                                "Stopped listening after {} s of quiet. {} to start again.",
                                waited.as_secs(),
                                match crate::settings::current().assistant.wake_word {
                                    WakeWord::On => "Say \"Computer\" or hold the microphone",
                                    WakeWord::Off => "Hold the microphone",
                                }
                            ),
                        });
                        let settings = crate::settings::current();
                        if settings.assistant.say_idle
                            && let Some(api) = Api::new(&settings)
                        {
                            self.say(&api, "I'll stop listening now.");
                            self.player().wait_idle(Duration::from_secs(10));
                        }
                    }
                }
                Ok(Request::SceneDismissed) => {
                    self.view = None;
                }
                Ok(Request::ViewOpened { id, scene }) => {
                    self.view = Some(OpenView { scene: *scene, saved: Some(id) });
                }
                Ok(Request::ViewSaved { id, scene }) => {
                    if let Some(view) = self.view.as_mut().filter(|view| view.scene == *scene) {
                        view.saved = Some(id);
                    }
                }
                Ok(Request::ViewDeleted(id)) => {
                    if let Some(view) = self.view.as_mut().filter(|view| view.saved == Some(id)) {
                        view.saved = None;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn start_dictation(&mut self, dictation: Dictation) {
        if self.session {
            self.close_session();
        }
        let prompt = match &dictation {
            Dictation::Item(list) => format!("Say what to add to {list}…"),
            Dictation::NewList => "Say the new list's name…".to_owned(),
        };
        self.dictation = Some((dictation, Instant::now()));
        self.player().play(clips::chime());
        set_capture(Capture::Listening);
        self.ui.send(UiEvent::Assistant(AssistantState::Listening));
        self.ui.send(UiEvent::Line { speaker: Speaker::Notice, text: prompt });
    }

    /// Stops waiting for dictation, saying `notice` if there's one.
    fn end_dictation(&mut self, notice: Option<String>) {
        self.speaking = None;
        if self.dictation.take().is_none() {
            return;
        }
        set_capture(Capture::Off);
        self.ui.send(UiEvent::Assistant(AssistantState::Idle));
        if let Some(text) = notice {
            self.ui.send(UiEvent::Said { speaker: Speaker::Notice, text });
        }
    }

    /// Transcribes the dictated phrase and adds it.
    fn dictate(&mut self, heard: Heard) {
        let Some((dictation, _)) = self.dictation.clone() else { return };
        set_capture(Capture::Busy);
        self.ui.send(UiEvent::Assistant(AssistantState::Thinking));
        let settings = crate::settings::current();
        let Some(api) = Api::new(&settings) else {
            return self.end_dictation(Some("No assistant endpoint is set.".into()));
        };
        let heard = match self.hear(&api, heard) {
            Hearing::Text { text, .. } => text,
            Hearing::Cancelled => return self.end_dictation(None),
            Hearing::Failed { detail, message } => {
                log::warn!("dictation: {detail}");
                return self.end_dictation(Some(message));
            }
        };
        let text = settings.recording.corrections.apply(heard.trim()).trim_end_matches(['.', '!', '?']).trim().to_owned();
        log::info!("dictated {text:?}");
        if text.is_empty() || is_noise(&voice_core::text::normalize_transcript(&text)) {
            return self.end_dictation(Some("Didn't catch that.".into()));
        }
        let notice = match &dictation {
            Dictation::Item(list) => match crate::lists::change(|l| l.add_items(list, std::slice::from_ref(&text))) {
                Ok((list, 1)) => format!("Added \"{text}\" to {list}."),
                Ok((list, _)) => format!("\"{text}\" is already on {list}."),
                Err(e) => format!("Couldn't add it: {e}."),
            },
            Dictation::NewList => match crate::lists::change(|l| l.create(&text)) {
                Ok(_) => format!("Made the list \"{text}\"."),
                Err(e) => format!("Couldn't make the list: {e}."),
            },
        };
        self.end_dictation(Some(notice));
    }

    fn open_session(&mut self) {
        self.last_activity = Instant::now();
        self.addressed = true;
        self.follow_ups = 0;
        if self.session && crate::audio::capture_mode() == Capture::Listening {
            return; // already listening (e.g. after an interrupt)
        }
        self.session = true;
        self.player().play(clips::chime());
        set_capture(Capture::Listening);
        self.ui.send(UiEvent::Assistant(AssistantState::Listening));
        self.get_ready();
    }

    /// Does what can be done before the question is known, on threads of their own: connects to
    /// the model's server, and makes the tools part of the request.
    fn get_ready(&self) {
        crate::net::stay_awake(true);
        let settings = crate::settings::current();
        let Some(api) = Api::new(&settings) else { return };
        api.warm();
        prepare::start(self.authoring);
    }

    /// The microphone button (`w7c_ui::Talk`).
    fn talk(&mut self, talk: Talk) {
        match talk {
            // Listen until let go: like the wake word, but no chime (the button turning red is the
            // cue, and the chime would be in the recording). Mid-answer, `send` already stopped
            // the answer and set Held.
            Talk::Hold => {
                self.end_dictation(None);
                self.last_activity = Instant::now();
                self.addressed = true;
                self.follow_ups = 0;
                self.session = true;
                set_capture(Capture::Held);
                self.ui.send(UiEvent::Assistant(AssistantState::Listening));
                self.ui.send(UiEvent::Line { speaker: Speaker::Notice, text: "Listening… let go to send".into() });
                self.get_ready();
            }
            // A tap: listen until a pause, as before; the moment held is dropped.
            Talk::Tapped => {
                self.speaking = None;
                self.end_dictation(None);
                self.open_session();
            }
            Talk::Send if crate::audio::capture_mode() == Capture::Held => crate::audio::send_held(),
            // It already ended (the longest utterance, or memory ran out) and was sent.
            Talk::Send => {}
        }
    }

    /// After a reply that may be followed up (or a hold with nothing said): listen for more, or
    /// wait for the wake word or button (`assistant.after_answer`; the conversation is remembered
    /// either way).
    fn listen_or_wait(&mut self) {
        match crate::settings::current().assistant.after_answer {
            AfterAnswer::Listen | AfterAnswer::Question => {
                set_capture(Capture::Listening);
                self.ui.send(UiEvent::Assistant(AssistantState::Listening));
                self.last_activity = Instant::now();
            }
            AfterAnswer::Wait => {
                log::info!("waiting for the wake word or button");
                self.rest();
            }
        }
    }

    /// Whether someone is still speaking (an utterance is being heard). Past [`SPEAKING_LIMIT`]
    /// its end was missed: then no longer.
    fn still_speaking(&mut self) -> bool {
        match self.speaking {
            Some(since) if since.elapsed() < SPEAKING_LIMIT => true,
            Some(_) => {
                log::warn!("an utterance never ended; listening may time out again");
                self.speaking = None;
                false
            }
            None => false,
        }
    }

    /// Transcribes a piece of the utterance being spoken, and shows what's been heard so far.
    fn hear_piece(&mut self, generation: u32, piece: Piece) {
        if self.speaking.is_none() {
            return; // the utterance was dropped
        }
        if self.monologue.generation != generation {
            self.monologue = Monologue::new(generation);
        }
        self.last_activity = Instant::now();
        let settings = crate::settings::current();
        let started = Instant::now();
        let text = match Api::new(&settings).map(|api| api.transcribe_file(std::path::Path::new(spool::PATH), piece.start, piece.len)) {
            Some(Ok(text)) => Some(text),
            Some(Err(e)) => {
                log::warn!("a piece of speech: {e:#} (tried again at the end)");
                None
            }
            None => None,
        };
        log::info!("heard a piece: {} ms of speech in {} ms", piece.len as u64 * 1000 / 16_000, started.elapsed().as_millis());
        self.monologue.pieces.push((piece, text));
        let so_far = settings.recording.corrections.apply(&self.monologue.text()).into_owned();
        if !so_far.is_empty() {
            // The end of it: the line shows a sentence or two.
            let start = so_far.char_indices().rev().nth(TRANSCRIPT_TAIL).map_or(0, |(i, _)| i);
            let tail = if start > 0 { format!("…{}", &so_far[start..]) } else { so_far };
            self.ui.send(UiEvent::Line { speaker: Speaker::User, text: tail });
        }
    }

    /// Transcribes what the speaker has said since the last piece, during a pause.
    fn hear_early(&mut self, generation: u32, pause: spool::Pause, piece: Piece) {
        // Dropped, or already talking again (then the next pause has all of it).
        if self.speaking.is_none() || !pause.lasts() {
            return;
        }
        if self.monologue.generation != generation {
            self.monologue = Monologue::new(generation);
        }
        let started = Instant::now();
        let Some(api) = Api::new(&crate::settings::current()) else { return };
        // Given up when the speaker goes on.
        match api.with_cancel(spool::pause_over).transcribe_file(std::path::Path::new(spool::PATH), piece.start, piece.len) {
            Ok(text) => {
                log::info!("heard {} ms of speech during the pause, in {} ms", piece.len as u64 * 1000 / 16_000, started.elapsed().as_millis());
                self.monologue.early = Some((piece, text));
            }
            Err(_) if spool::pause_over() => log::info!("the speaker went on after a pause"),
            Err(e) => log::warn!("speech to text during the pause: {e:#} (tried again at the end)"),
        }
    }

    /// What was said, as text: transcribes the utterance, or the rest of it.
    fn hear(&mut self, api: &Api, heard: Heard) -> Hearing {
        let cant_reach = |e: &anyhow::Error| Hearing::Failed {
            detail: format!("{e:#}"),
            message: format!("Can't reach speech to text ({}).", api.speech_to_text_label()),
        };
        match heard {
            Heard::Samples(samples) => {
                let audio_ms = (samples.len() as u64 * 1000 / 16_000) as u32;
                match api.transcribe(&samples) {
                    Ok(text) => Hearing::Text { text, pieces: 1, audio_ms, lost_ms: 0 },
                    Err(_) if cancelled() => Hearing::Cancelled,
                    Err(e) => cant_reach(&e),
                }
            }
            Heard::Spooled { generation, last, speech_end, ms, lost_ms, ok } => {
                let mut heard = std::mem::take(&mut self.monologue);
                if heard.generation != generation {
                    heard = Monologue::new(generation);
                }
                let last = last.map(|piece| (piece, heard.heard_early(piece, speech_end)));
                let mut pieces = heard.pieces;
                pieces.extend(last);
                // The last piece, and any that failed while the speaker went on (once more; if
                // speech to text is down, the rest aren't tried).
                let mut failure = None;
                for (piece, text) in pieces.iter_mut().filter(|(_, text)| text.is_none()) {
                    if failure.is_some() {
                        break;
                    }
                    match api.transcribe_file(std::path::Path::new(spool::PATH), piece.start, piece.len) {
                        Ok(heard) => *text = Some(heard),
                        Err(_) if cancelled() => {
                            spool::clear(generation);
                            return Hearing::Cancelled;
                        }
                        Err(e) => failure = Some(e),
                    }
                }
                spool::clear(generation);
                let count = pieces.len();
                let monologue = Monologue { generation, pieces, early: None };
                if monologue.pieces.iter().all(|(_, text)| text.is_none()) {
                    return match failure {
                        Some(e) => cant_reach(&e),
                        None => Hearing::Failed {
                            detail: format!("nothing of the {ms} ms utterance reached the card"),
                            message: "Couldn't hear that: the memory card didn't take it.".into(),
                        },
                    };
                }
                let gaps = monologue.pieces.iter().any(|(_, text)| text.is_none());
                if gaps || !ok || lost_ms > 1000 {
                    self.ui.send(UiEvent::Said { speaker: Speaker::Notice, text: "Part of what you said couldn't be heard.".into() });
                }
                Hearing::Text { text: monologue.text(), pieces: count, audio_ms: ms, lost_ms }
            }
        }
    }

    fn close_session(&mut self) {
        self.speaking = None;
        crate::chatlog::end();
        http::keep_connection(false);
        prepare::stop();
        crate::net::stay_awake(false);
        self.session = false;
        self.authoring = false;
        set_capture(Capture::Off);
        self.notes.clear();
        self.ui.send(UiEvent::Assistant(AssistantState::Idle));
    }

    /// Closes the session until the user calls again. A test round still on screen is still being
    /// worked on: its guide stays.
    fn rest(&mut self) {
        let testing = self.authoring && crate::live::preview_shown().is_some();
        self.close_session();
        self.authoring = testing;
    }

    /// Ends the session because the endpoint failed; the error stays on screen.
    fn fail_session(&mut self, message: &str) {
        log::error!("{message}");
        crate::chatlog::end();
        http::keep_connection(false);
        prepare::stop();
        crate::net::stay_awake(false);
        self.session = false;
        set_capture(Capture::Off);
        self.ui.send(UiEvent::Line { speaker: Speaker::Notice, text: message.to_owned() });
        self.ui.send(UiEvent::Assistant(AssistantState::Error));
    }

    fn turn(&mut self, input: Input) {
        // Whatever was being said is either this input or dropped with it.
        self.speaking = None;
        BUSY.store(true, Ordering::Release);
        CANCEL.store(false, Ordering::Release);
        set_capture(Capture::Busy);
        self.turn_started = Instant::now();
        self.first_audio = false;
        self.spoken.clear();
        self.speech_failed = None;
        self.fetches = 0;
        self.searches = 0;
        self.ui.send(UiEvent::Assistant(AssistantState::Thinking));

        if self.authoring && crate::live::take_finished() {
            self.authoring = false;
        }
        let follow_up = matches!(input, Input::Speech(_)) && !self.addressed;
        let outcome = self.converse(input, follow_up);

        if !cancelled() {
            self.player().wait_idle(Duration::from_secs(120));
            // An interrupt while the answer played flushed the player: no guard then.
            if !cancelled() {
                std::thread::sleep(GUARD);
            }
        }
        BUSY.store(false, Ordering::Release);
        // Read once the answer has played (that's when interrupts come), and cleared with the
        // turn: what runs between turns (dictation, a goodbye, a widget's tool) isn't cancelled.
        let cancelled = CANCEL.swap(false, Ordering::AcqRel);
        log::info!(
            "turn done in {} ms (agent stack left {} B)",
            self.turn_started.elapsed().as_millis(),
            stack_left()
        );
        crate::internal_ram("turn");
        if cancelled {
            // `interrupt` already set listening or closed; follow it.
            self.session = crate::audio::capture_mode() != Capture::Off;
            if !self.session {
                self.close_session();
            }
            self.last_activity = Instant::now();
            return;
        }
        if outcome.answered {
            self.addressed = false;
            if follow_up {
                self.follow_ups = self.follow_ups.saturating_add(1);
            }
        }
        let follow_ups = crate::settings::current().assistant.follow_ups.map(|f| f.get());
        // A reply that asks the user something waits for the answer, whatever else says to close.
        let asked = outcome.answered && !self.spoken.is_empty() && asks_question(&self.last_reply);
        if let Some(error) = outcome.error {
            self.fail_session(&error);
        } else if !self.session {
            self.close_session();
        } else if outcome.close && !asked {
            log::info!("closing the conversation: {}", if outcome.answered { "end_conversation" } else { "not meant for me" });
            self.close_session();
        } else if outcome.answered && !asked && crate::settings::current().assistant.after_answer == AfterAnswer::Question {
            log::info!("answered without a question; waiting for the wake word or button");
            self.rest();
        } else if let Some(limit) = follow_ups
            && outcome.answered
            && !self.authoring
            && self.follow_ups >= limit.saturating_add(if asked { QUESTION_GRACE } else { 0 })
        {
            log::info!("{} follow-ups without the wake word; closing the conversation", self.follow_ups);
            self.close_session();
        } else {
            self.listen_or_wait();
        }
    }

    fn converse(&mut self, input: Input, follow_up: bool) -> Outcome {
        let settings = crate::settings::current();
        crate::chatlog::begin();
        http::keep_connection(true);
        crate::net::stay_awake(true);
        let Some(api) = Api::new(&settings) else {
            return Outcome {
                error: Some("No chat model is set: choose one under Assistant on the web page.".into()),
                ..Outcome::default()
            };
        };
        let transcript = match input {
            Input::Text(text) => {
                api.log("typed", || json!({ "text": text }));
                text
            }
            Input::Speech(heard) => {
                let started = Instant::now();
                match self.hear(&api, heard) {
                    Hearing::Text { text, pieces, audio_ms, lost_ms } => {
                        log::info!(">> {text:?} (speech to text {} ms)", started.elapsed().as_millis());
                        let corrected = settings.recording.corrections.apply(&text).into_owned();
                        api.log("heard", || {
                            json!({
                                "text": text, "corrected": corrected, "ms": started.elapsed().as_millis() as u64,
                                "pieces": pieces, "audio_ms": audio_ms, "lost_ms": lost_ms,
                            })
                        });
                        corrected
                    }
                    Hearing::Cancelled => {
                        log::info!("transcription cancelled");
                        return Outcome::default();
                    }
                    Hearing::Failed { detail, message } => {
                        log::error!("transcription failed: {detail}");
                        api.log("error", || json!({ "speech_to_text": detail }));
                        return Outcome { error: Some(message), ..Outcome::default() };
                    }
                }
            }
        };
        if is_noise(&transcript) || cancelled() {
            log::info!("ignored: {transcript:?}");
            api.log("ignored", || json!({ "why": if cancelled() { "interrupted" } else { "noise" } }));
            if !cancelled() {
                // Otherwise it looks as if it's still listening to what was just said.
                self.ui.send(UiEvent::Line { speaker: Speaker::Notice, text: "Didn't catch that. Say it again?".into() });
            }
            return Outcome::default();
        }
        if follow_up && !self.meant_for_me(&transcript) {
            api.log("ignored", || json!({ "why": "not meant for the assistant" }));
            return Outcome { close: true, ..Outcome::default() };
        }
        self.ui.send(UiEvent::Said { speaker: Speaker::User, text: transcript.clone() });

        let mut user = transcript;
        if !self.notes.is_empty() {
            user = format!("[On screen: {}] {user}", self.notes.join(" "));
            self.notes.clear();
        }
        let preparing = Instant::now();
        let mut prompt = system_prompt(&settings, self.view.as_ref(), &self.home);
        if self.authoring {
            prompt.push_str("\n\n");
            prompt.push_str(voice_core::live::AUTHORING_GUIDE);
        }
        let system = Message::new(Role::System, prompt);
        self.history.expire(Instant::now());
        let mut exchange = vec![Message::new(Role::User, user)];
        let prompt_ms = preparing.elapsed().as_millis();
        self.tools = prepare::take(self.authoring, cancelled);
        log::info!("request prepared in {} ms (instructions {prompt_ms} ms)", preparing.elapsed().as_millis());
        // Rounds that may call tools; one more, without tools, makes the model answer in words.
        let usual_rounds = usize::from(settings.assistant.max_tool_rounds.get());
        let rounds = |authoring: bool| if authoring { usual_rounds.max(AUTHORING_TOOL_ROUNDS) } else { usual_rounds };
        let mut tool_rounds = rounds(self.authoring);
        let mut preview_offered = self.authoring;

        let mut outcome = Outcome::default();
        let mut llm_failed = false;
        let mut answered = false;
        let mut reply = String::new();
        // Asked once per turn to redo a tool call it wrote as text.
        let mut nudged = false;
        for round in 0..=rounds(true) {
            if round > tool_rounds {
                break;
            }
            if cancelled() || self.speech_failed.is_some() {
                break;
            }
            // The last round offers no tools, so the model has to answer.
            let toolset = self.tools.clone();
            let (tools, tools_json): (&[serde_json::Value], &str) =
                if round == tool_rounds { (&[], "") } else { (&toolset.definitions, &toolset.json) };
            // The history is read in place: a long conversation's is tens of kilobytes.
            let messages = std::iter::once(&system).chain(self.history.messages()).chain(&exchange);
            let body = build_request_with(api.model_id(), messages, tools_json, api.options());
            let (round_text, calls, markup) = match self.stream_reply(&api, &body) {
                Ok(result) => result,
                Err(e) if !cancelled() && self.spoken.is_empty() && exchange.iter().any(|m| m.image.is_some()) => {
                    // Most likely the model takes no pictures: say so in their place, stop offering
                    // screen_look, and go on.
                    log::warn!("chat failed with a picture in it ({e:#}); not sending pictures again");
                    IMAGES_REFUSED.store(true, Ordering::Relaxed);
                    for message in &mut exchange {
                        if message.image.take().is_some() {
                            message.content = "The picture couldn't be sent: this model doesn't take pictures.".into();
                        }
                    }
                    self.tools = prepare::again(&toolset, self.authoring);
                    continue;
                }
                Err(e) => {
                    if !cancelled() {
                        log::error!("chat failed: {e:#}");
                        api.log("error", || json!({ "chat": format!("{e:#}") }));
                        llm_failed = true;
                    }
                    break;
                }
            };
            let recovery = recover(calls, &markup, tools);
            for line in &recovery.log {
                log::warn!("tool-call markup: {line}");
            }
            if !recovery.log.is_empty() {
                api.log("recovered", || json!({ "log": recovery.log, "calls": calls_json(&recovery.calls), "retry": recovery.retry }));
            }
            let calls = recovery.calls;
            if calls.is_empty() && recovery.retry && !nudged && round < tool_rounds {
                nudged = true;
                api.log("nudged", || json!({ "message": RETRY_NUDGE }));
                exchange.push(Message::new(Role::Assistant, round_text));
                exchange.push(Message::new(Role::User, RETRY_NUDGE.to_owned()));
                continue;
            }
            let round_spoke = round_text.trim().to_owned();
            if !round_text.is_empty() {
                if !reply.is_empty() {
                    reply.push(' ');
                }
                reply.push_str(&round_text);
            }
            if calls.is_empty() || round == tool_rounds {
                if !calls.is_empty() {
                    log::warn!("tool calls after the last round ignored");
                    api.log("ignored", || json!({ "why": "tool calls after the last round", "calls": calls_json(&calls) }));
                    if self.spoken.is_empty() {
                        self.say(&api, TOOL_LIMIT_LINE);
                    }
                }
                exchange.push(Message::new(Role::Assistant, round_text));
                answered = !reply.is_empty();
                break;
            }
            exchange.push(Message::assistant_calls(round_text, calls.clone()));
            // Pictures can't go in tool results; they follow them as a user message.
            let mut pictures = Vec::new();
            // What the model said it's doing is spoken while the tool runs: once a round, not for
            // quick actions (`tools::QUIET`), and not when this round's text already said something.
            let mut narration = None;
            let mut narrate_next = round_spoke.is_empty() && !cancelled();
            for call in calls {
                let (arguments, said) =
                    if self.tools.narrated.contains(&call.name) { take_narration(&call.arguments) } else { (call.arguments.clone(), None) };
                if let Some(words) = said.as_deref().filter(|_| narrate_next && !tools::QUIET.contains(&call.name.as_str())) {
                    narrate_next = false;
                    log::info!("saying: {words:?}");
                    narration = narrate(&api, self.player(), words);
                    self.ui.send(UiEvent::Transcript { speaker: Speaker::Assistant, text: words.to_owned() });
                }
                let started = Instant::now();
                let result = self.call_tool(&call.name, &arguments, said.as_deref());
                log::info!("tool {}({arguments}) -> {}", call.name, result.content);
                api.log("tool", || {
                    json!({
                        "id": call.id,
                        "name": call.name,
                        "arguments": serde_json::from_str::<serde_json::Value>(&arguments).unwrap_or_else(|_| arguments.as_str().into()),
                        "said": said,
                        "result": result.content,
                        "picture": result.image.is_some(),
                        "end_conversation": result.end_conversation,
                        "ms": started.elapsed().as_millis() as u64,
                    })
                });
                outcome.close |= result.end_conversation;
                exchange.push(Message::tool_result(call.id, result.content));
                pictures.extend(result.image);
            }
            if let Some(narration) = narration {
                narration.join().ok();
            }
            for picture in pictures {
                exchange.push(Message::user_with_image("The screen as it looks now (from screen_look).", picture));
            }
            answered = true;
            if self.authoring && !preview_offered {
                // live_start turned authoring on: offer live_preview, and its rounds, this turn.
                self.tools = prepare::again(&toolset, true);
                tool_rounds = rounds(true);
                preview_offered = true;
            }
        }

        if let Some(error) = self.speech_failed.take() {
            log::error!("speech failed: {error}");
            api.log("error", || json!({ "text_to_speech": error }));
            outcome.error = Some(format!("Can't get speech from {}: {error:.160}", api.text_to_speech_label()));
            return outcome;
        }
        if !cancelled() && self.spoken.is_empty() {
            if llm_failed {
                self.say(&api, LLM_ERROR_LINE);
            } else if !answered {
                self.say(&api, NO_ANSWER_LINE);
            }
        }
        if !self.spoken.is_empty() {
            self.last_reply = self.spoken.join(" ");
            self.ui.send(UiEvent::Transcript { speaker: Speaker::Assistant, text: self.last_reply.clone() });
        }
        outcome.answered = answered || !self.spoken.is_empty();
        if !llm_failed && !self.spoken.is_empty() {
            if cancelled() {
                // Keep only what was heard.
                exchange.truncate(1);
                exchange.push(Message::new(Role::Assistant, self.spoken.join(" ")));
            }
            self.history.record(exchange, Instant::now());
        }
        log::info!("<< {reply:?} ({} ms)", self.turn_started.elapsed().as_millis());
        api.log("turn", || {
            json!({
                "ms": self.turn_started.elapsed().as_millis() as u64,
                "reply": reply,
                "spoken": self.spoken,
                "answered": outcome.answered,
                "end_conversation": outcome.close,
                "interrupted": cancelled(),
                "failed": llm_failed,
            })
        });
        outcome
    }

    /// Asks the checker whether `heard`, said after a reply without the wake word, was meant for
    /// the assistant. A failed or slow check counts as yes: it may let room talk through, but
    /// never ignores the user.
    fn meant_for_me(&self, heard: &str) -> bool {
        let Some(checker) = Checker::new(cancelled) else { return true };
        checker.check(&Check::Addressed { last_reply: &self.last_reply, heard })
    }

    /// Streams one chat round, speaking sentences as they complete. Returns the round's text, its
    /// tool calls, and any tool-call markup taken out of the text (`voice_core::tool_markup`).
    fn stream_reply(&mut self, api: &Api, body: &str) -> Result<(String, Vec<ToolCall>, String)> {
        // Read on its own thread, so the stream never sits unread while a sentence is spoken.
        let started = Instant::now();
        let mut response = api.chat(body)?.pump(MAX_REPLY_BYTES, cancelled)?;
        // For saved chats: the reply as sent, in full, and any reasoning sent apart from it.
        let (mut sent, mut reasoning) = (String::new(), String::new());
        let mut sse = SseParser::default();
        let mut chat = ChatStream::default();
        let mut think = ThinkFilter::default();
        let mut markup = MarkupFilter::default();
        // The reply as sent (logged when it has tool-call markup in it).
        let mut raw = String::new();
        let mut splitter = SentenceSplitter::default();
        let mut text = String::new();
        let mut stream_error: Option<String> = None;
        let mut first_token = true;
        let mut buf = vec![0u8; 1024];
        'read: loop {
            if cancelled() {
                break;
            }
            let n = response.read(&mut buf, &cancelled)?;
            if n == 0 {
                break;
            }
            let mut sentences = Vec::new();
            sse.feed(&buf[..n], &mut |data| match chat.feed(data) {
                Ok(delta) => {
                    if api.saving() {
                        sent.push_str(&delta.content);
                        reasoning.push_str(&delta.reasoning);
                    }
                    if !delta.content.is_empty() {
                        if raw.len() < 8 * 1024 {
                            raw.push_str(&delta.content);
                        }
                        sentences.extend(splitter.push(&markup.push(&think.push(&delta.content))));
                    }
                }
                Err(e) => stream_error = Some(e),
            });
            if first_token && (!sentences.is_empty() || chat.done()) {
                first_token = false;
                log::info!("model replied after {} ms", self.turn_started.elapsed().as_millis());
            }
            for sentence in sentences {
                append(&mut text, &sentence);
                if !self.say(api, &sentence) {
                    break 'read;
                }
            }
            if stream_error.is_some() || chat.done() {
                break;
            }
        }
        if chat.done() && stream_error.is_none() && !cancelled() {
            // So the next round goes over the same connection.
            response.finish(Duration::from_millis(300));
        }
        let calls = chat.take_tool_calls();
        let usage = api.count_usage(chat.usage_or_estimate(body.len()));
        api.log("reply", || {
            json!({
                "ms": started.elapsed().as_millis() as u64,
                "content": sent,
                "reasoning": (!reasoning.is_empty()).then_some(&reasoning),
                "tool_calls": calls_json(&calls),
                "finish_reason": chat.finish_reason(),
                "usage": usage,
                "complete": chat.done(),
                "error": stream_error,
            })
        });
        if let Some(e) = stream_error {
            anyhow::bail!(e);
        }
        let ending = markup.push(&think.finish());
        let (ending_rest, markup) = markup.finish();
        if !markup.is_empty() {
            log::warn!("reply with tool-call markup: {:.3000}", raw.escape_debug());
        }
        if !cancelled() && self.speech_failed.is_none() {
            let mut rest = splitter.push(&(ending + &ending_rest));
            rest.extend(splitter.finish());
            for sentence in rest {
                append(&mut text, &sentence);
                if !self.say(api, &sentence) {
                    break;
                }
            }
        }
        Ok((text, calls, markup))
    }

    /// Records why speech failed, unless the turn was interrupted (which also stops requests).
    fn speech_failure(&mut self, error: anyhow::Error) {
        if !cancelled() {
            self.speech_failed = Some(format!("{error:#}"));
        }
    }

    /// Speaks one sentence: streams its speech into the player behind a marker that shows the
    /// sentence when it starts playing. Returns false when the turn should stop.
    fn say(&mut self, api: &Api, sentence: &str) -> bool {
        let Some(text) = clean_for_speech(sentence) else { return true };
        if cancelled() {
            return false;
        }
        let player = self.player().clone();
        let mut first = Some(());
        let spoken = stream_speech(api, &player, &text, || {
            if first.take().is_some() {
                self.announce(&text);
            }
        });
        match spoken {
            Ok(()) if cancelled() => false,
            Ok(()) => {
                self.spoken.push(text);
                true
            }
            Err(e) => {
                self.speech_failure(e);
                false
            }
        }
    }

    /// Queues the marker that shows `text` (and the speaking state) when its audio starts.
    fn announce(&mut self, text: &str) {
        if !self.first_audio {
            self.first_audio = true;
            log::info!("first audio queued {} ms after the turn started", self.turn_started.elapsed().as_millis());
        }
        let text = text.to_owned();
        self.player().mark(move || {
            UiHandle.send(UiEvent::Assistant(AssistantState::Speaking));
            UiHandle.send(UiEvent::Line { speaker: Speaker::Assistant, text });
        });
    }

    /// A widget's tool action: run it now and tell the model what happened next time.
    fn widget_tool(&mut self, action: ToolAction, value: Option<serde_json::Value>) {
        let mut args = action.args.clone();
        if let (Some(name), Some(value)) = (&action.value_arg, value) {
            args.insert(name.clone(), value);
        }
        let arguments = serde_json::Value::Object(args).to_string();
        let result = self.call_tool(&action.tool, &arguments, None);
        log::info!("widget tool {}({arguments}) -> {}", action.tool, result.content);
        let call = ToolCall { id: format!("widget_{}", self.history.len()), name: action.tool.clone(), arguments };
        self.history.record(
            vec![Message::assistant_calls("", vec![call.clone()]), Message::tool_result(call.id, result.content)],
            Instant::now(),
        );
    }
}

/// Appends a sentence to the round's text.
/// Tool calls as saved chats show them: the arguments as JSON when they are.
fn calls_json(calls: &[ToolCall]) -> serde_json::Value {
    calls
        .iter()
        .map(|c| {
            let arguments = serde_json::from_str::<serde_json::Value>(&c.arguments).unwrap_or_else(|_| c.arguments.as_str().into());
            json!({ "id": c.id, "name": c.name, "arguments": arguments })
        })
        .collect()
}

fn append(text: &mut String, sentence: &str) {
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(sentence);
}

/// Streams the speech for `text` into `player`, calling `starting` just before its first audio
/// is queued (to put the marker that shows it there).
fn stream_speech(api: &Api, player: &Player, text: &str, mut starting: impl FnMut()) -> Result<()> {
    let requested = Instant::now();
    let mut body = api.speech(text)?;
    let head_ms = requested.elapsed().as_millis();
    let mut first_bytes_ms = None;
    let mut total_bytes = 0usize;
    let mut reads = 0u32;
    let mut buf = vec![0u8; 2048];
    let mut pcm: Vec<i16> = Vec::with_capacity(SPEECH_CHUNK);
    let mut odd: Option<u8> = None;
    let mut started = false;
    loop {
        if cancelled() {
            return Ok(());
        }
        let n = body.read(&mut buf, &cancelled)?;
        if n == 0 {
            break;
        }
        first_bytes_ms.get_or_insert(requested.elapsed().as_millis());
        total_bytes += n;
        reads += 1;
        let mut bytes = &buf[..n];
        if let Some(low) = odd.take() {
            pcm.push(i16::from_le_bytes([low, bytes[0]]));
            bytes = &bytes[1..];
        }
        let mut pairs = bytes.chunks_exact(2);
        pcm.extend(pairs.by_ref().map(|p| i16::from_le_bytes([p[0], p[1]])));
        odd = pairs.remainder().first().copied();
        if pcm.len() >= SPEECH_CHUNK {
            if !started {
                started = true;
                starting();
            }
            player.play(std::mem::replace(&mut pcm, Vec::with_capacity(SPEECH_CHUNK)));
        }
    }
    if !pcm.is_empty() {
        if !started {
            starting();
        }
        player.play(pcm);
    }
    log::info!(
        "speech for {} chars: head {head_ms} ms, first bytes {first_bytes_ms:?} ms, {total_bytes} B in {reads} reads, {} ms",
        text.len(),
        requested.elapsed().as_millis()
    );
    Ok(())
}

/// Says `words` (what the assistant is doing) while a tool runs: fetched and queued on its own
/// thread, so the tool doesn't wait for the speech. Join it before anything else is queued, so
/// the audio doesn't interleave. Back to the thinking state when it has played.
fn narrate(api: &Api, player: &Player, words: &str) -> Option<std::thread::JoinHandle<()>> {
    let text = clean_for_speech(words)?;
    let (api, player) = (api.clone(), player.clone());
    spawn(c"narrate", Core::Core1, 4, Stack::Psram(24 * 1024), move || {
        let shown = text.clone();
        let marker = player.clone();
        let spoken = stream_speech(&api, &player, &text, || {
            let shown = shown.clone();
            marker.mark(move || {
                UiHandle.send(UiEvent::Assistant(AssistantState::Speaking));
                UiHandle.send(UiEvent::Line { speaker: Speaker::Assistant, text: shown });
            });
        });
        match spoken {
            Ok(()) => player.mark(|| UiHandle.send(UiEvent::Assistant(AssistantState::Thinking))),
            Err(e) => log::warn!("saying what the assistant is doing: {e:#}"),
        }
    })
    .map_err(|e| log::warn!("narration thread: {e:#}"))
    .ok()
}

/// The instructions for a turn: the owner's (or the default) prompt, then what the model should
/// know now: the time, a recording, live programs, and what's on screen (the open `view`, unless
/// the user has gone to the home screen from it, else `home`), so it can change or rearrange it.
fn system_prompt(settings: &Settings, view: Option<&OpenView>, home: &Scene) -> String {
    let mut prompt =
        settings.assistant.system_prompt.as_ref().map_or(DEFAULT_SYSTEM_PROMPT, |p| p.as_str()).to_owned();
    prompt.push_str("\n\n");
    prompt.push_str(NARRATION_GUIDE);
    prompt.push_str("\n\n");
    prompt.push_str(listening_guide(settings.assistant.after_answer));
    if let Some(t) = crate::clock::local_time() {
        prompt.push_str("\n\n");
        prompt.push_str(&time_line(t.year, t.month, t.day, t.weekday, t.hour, t.minute));
    }
    if let Some((meta, running_s, _)) = crate::capture::status() {
        prompt.push_str(&format!(
            "\n\n{} has been running for {}{}.",
            crate::capture::describe_kind(meta.kind),
            crate::capture::duration_words(running_s),
            if meta.kind == voice_core::capture::SessionKind::Notes {
                "; use notes_get to answer questions about the conversation"
            } else {
                ""
            }
        ));
    }
    let running: Vec<String> = crate::live::list()
        .into_iter()
        .filter(|p| p.enabled)
        .map(|p| {
            format!("\"{}\" ({}: {})", p.name, p.place.text(), p.purpose)
        })
        .collect();
    if !running.is_empty() {
        prompt.push_str(&format!(
            "\n\nLive programs keep these on the screen: {}. To change how one looks or what it shows, call \
             live_edit with its name; ui_show only puts up a one-off view and doesn't have the program's data.",
            running.join("; ")
        ));
    }
    let preview = if view.is_none() { crate::live::preview_shown() } else { None };
    // The user went to the home screen from the view (the Home button); it's open behind.
    let behind = matches!(crate::ui::front(), w7c_ui::Front::Home { .. });
    let saved = |view: &OpenView| {
        view.saved.and_then(crate::views::name).map(|name| format!(", saved as \"{name}\"")).unwrap_or_default()
    };
    let home_now = |prompt: &mut String| {
        let live = crate::live::scenes();
        let live: Vec<_> = live.iter().map(|(placement, scene)| (*placement, scene)).collect();
        prompt.push_str(&format!(
            "\n\nOn screen now is the home screen{}: {}\n{}",
            if running.is_empty() { "" } else { ", with the live programs' cards in the free slots around its own" },
            home.to_compact_json(),
            voice_core::live::on_screen(None, home, &live, crate::ui::home_page()).layout_map()
        ))
    };
    match (view, preview) {
        (None, Some(preview)) => prompt.push_str(&format!(
            "\n\nOn screen now is the test round of the live program being written (live_preview), with the \
             approval card above its cards:\n{}",
            preview.layout_map()
        )),
        (Some(view), _) if behind => {
            prompt.push_str(&format!(
                "\n\nThe view you showed{} is still open, but the user has gone to the home screen from it (their \
                 Home button goes back and forth; ui_show puts a view in front again): {}",
                saved(view),
                view.scene.to_compact_json()
            ));
            home_now(&mut prompt);
        }
        (Some(view), _) => prompt.push_str(&format!(
            "\n\nOn screen now is the view you showed{} (to change, rearrange or add to it, call ui_show with the whole \
             scene, edited). It stays open until the user closes it or you show another; view_save keeps it to open \
             again later: {}\n{}",
            saved(view),
            view.scene.to_compact_json(),
            view.scene.layout_map()
        )),
        (None, None) => home_now(&mut prompt),
    }
    if let Some(covering) = crate::ui::covering() {
        prompt.push_str(&format!(
            "\n\nThe user has {covering} open in front of that, and sees it again when they close {covering}. A view you \
             show (ui_show) comes in front of the notes and lists screens, but not of settings."
        ));
    }
    prompt
}
