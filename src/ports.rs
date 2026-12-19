//! The ports the domain talks to; every external system is an adapter behind one.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::domain::people::Person;

pub const SAMPLE_RATE: u32 = 16_000;
/// One Silero VAD window at 16 kHz: 32 ms of mono s16le.
pub const FRAME_SAMPLES: usize = 512;
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;

/// Exactly `FRAME_SAMPLES` samples of mono s16le audio.
pub type Frame = Vec<i16>;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct AudioError(pub String);

pub trait AudioSource: Send {
    /// Frames until the source ends.
    fn frames(&mut self) -> BoxStream<'_, Result<Frame, AudioError>>;
}

/// Something eco can listen to: a microphone ("input") or what an output plays ("output").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub id: String,
    pub label: String,
    pub kind: String,
}

impl Device {
    pub fn new(id: &str, label: &str, kind: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: kind.into(),
        }
    }
}

/// Echo cancellation running on one microphone; dropping it stops it.
pub type EchoCancelling = Box<dyn Send>;

/// Why echo cancellation is not running.
#[derive(Debug, thiserror::Error)]
pub enum EchoError {
    /// The platform has none to offer: Windows' audio.
    #[cfg_attr(unix, allow(dead_code))]
    #[error("echo cancellation is not available on this system")]
    Unavailable,
    #[error(transparent)]
    Failed(#[from] AudioError),
}

/// The platform's audio: the devices eco can listen to, and capture from each.
pub trait AudioDevices: Send + Sync {
    /// Every device, the system defaults first.
    fn list(&self) -> BoxFuture<'static, Vec<Device>>;
    /// Mono s16le at `SAMPLE_RATE` from `device`.
    fn capture(&self, device: &Device) -> Box<dyn AudioSource>;
    /// The microphone `cancel_echo` runs on, with what the default output plays
    /// taken out; it hears only while that cancellation runs.
    fn capture_cancelled(&self) -> Box<dyn AudioSource>;
    /// Whether `cancel_echo` can run here; when not, it fails with `Unavailable`.
    fn cancels_echo(&self) -> bool;
    /// Start cancelling, on `mic` (a device id), what the default output plays.
    fn cancel_echo(&self, mic: &str) -> BoxFuture<'static, Result<EchoCancelling, EchoError>>;
}

/// Why a provider refused a request for good: retrying it changes nothing
/// until the user fixes the key or the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The key was refused (HTTP 401, 402 or 403, also a WebSocket handshake).
    Credential,
    /// The provider has no such model (HTTP 404).
    NotFound,
}

impl Refusal {
    /// The one classification of a provider's HTTP status; `None` for any other
    /// status, which is an outage that may pass.
    pub fn of(status: u16) -> Option<Self> {
        match status {
            401..=403 => Some(Self::Credential),
            404 => Some(Self::NotFound),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{why}")]
pub struct TranscriptionError {
    pub why: String,
    pub refusal: Option<Refusal>,
}

impl TranscriptionError {
    pub fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            refusal: None,
        }
    }

    /// A provider's reply with `status`, classified.
    pub fn replied(status: u16, why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            refusal: Refusal::of(status),
        }
    }
}

impl From<String> for TranscriptionError {
    fn from(why: String) -> Self {
        Self::new(why)
    }
}

/// A word said over `[start, end)`, in seconds, as the provider writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Words said over `[start, end)`, in seconds, and each of them timed when the
/// provider times words.
#[derive(Debug, Clone, PartialEq)]
pub struct Phrase {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub words: Vec<Word>,
}

impl Phrase {
    /// The phrase `by` seconds later.
    pub fn shifted(self, by: f64) -> Self {
        let later = |start: f64, end: f64| (by + start, by + end);
        let words = self.words.into_iter().map(|word| {
            let (start, end) = later(word.start, word.end);
            Word { start, end, ..word }
        });
        let (start, end) = later(self.start, self.end);
        Self {
            start,
            end,
            text: self.text,
            words: words.collect(),
        }
    }
}

/// What a provider heard in one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    /// What is said, phrase by phrase, timed from the clip's start.
    pub phrases: Vec<Phrase>,
    /// The provider's id for the request it billed the clip under, when it names one.
    pub request: Option<String>,
}

pub trait SpeechToText: Send + Sync {
    /// What is said in `pcm`.
    fn transcribe<'a>(
        &'a self,
        pcm: &'a [i16],
    ) -> BoxFuture<'a, Result<Transcript, TranscriptionError>>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct EmbeddingError(pub String);

pub trait SpeakerEmbedder: Send + Sync {
    /// A vector that lies close to other clips of the same voice.
    fn embed(&self, pcm: &[i16]) -> Result<Vec<f32>, EmbeddingError>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SegmentationError(pub String);

/// A stretch of audio with a constant number of voices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Voices {
    /// Seconds from the start of the audio.
    pub start: f64,
    pub end: f64,
    /// How many people talk at once: 0 silence, 1 one speaker, 2 overlapping ones.
    pub count: u8,
    /// The local speaker slots talking, one bit each, as the model numbers them
    /// in its window: a single bit for one speaker, two for an overlap.
    pub slots: u8,
}

/// Overlap-aware speech segmentation: how many voices talk in each stretch.
pub trait SpeechSegmenter: Send + Sync {
    /// Runs of constant voice count over `pcm` (16 kHz mono), in order, covering it.
    fn voices(&self, pcm: &[i16]) -> Result<Vec<Voices>, SegmentationError>;
}

/// What a streaming transcriber hears.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// The words of the phrase being spoken so far; they may still change.
    Partial(String),
    /// A finished phrase, timed from the start of the stream.
    Phrase(Phrase),
    /// The provider's id for the request the stream is billed under.
    Request(String),
}

/// A transcriber fed a live stream: the provider decides where speech ends,
/// says what it hears as it goes, and sends each finished phrase.
pub trait StreamingSpeechToText: Send + Sync {
    fn transcribe<'a>(
        &'a self,
        frames: BoxStream<'a, Frame>,
    ) -> BoxStream<'a, Result<Heard, TranscriptionError>>;
}

#[derive(Debug, thiserror::Error)]
pub enum BillingError {
    /// The key may not read what requests cost.
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Failed(String),
}

/// What a transcription provider charged for a request it named.
pub trait TranscriptionBilling: Send + Sync {
    /// The request's cost in USD; `None` while the provider does not list it yet.
    fn cost(&self, request: &str) -> BoxFuture<'static, Result<Option<f64>, BillingError>>;
}

#[derive(Debug, thiserror::Error)]
#[error("{why}")]
pub struct CompletionError {
    pub why: String,
    pub refusal: Option<Refusal>,
}

impl CompletionError {
    pub fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            refusal: None,
        }
    }

    /// A provider's reply with `status`, classified.
    pub fn replied(status: u16, why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            refusal: Refusal::of(status),
        }
    }
}

/// What a completion cost: prompt tokens, how many came from the provider's cache.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// One piece of a streamed completion.
#[derive(Debug, Clone, PartialEq)]
pub enum Chunk {
    Text(String),
    /// Reasoning a model shows before its answer; not part of the answer.
    Thinking(String),
    /// What the provider reports once the answer is complete.
    Usage(Usage),
}

/// A chat message. `cache` ends a stretch worth caching: the adapter marks it for
/// providers that need explicit marks and drops it otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
    pub cache: bool,
}

pub trait LanguageModel: Send + Sync {
    fn stream(
        &self,
        model: &str,
        messages: Vec<Message>,
    ) -> BoxStream<'static, Result<Chunk, CompletionError>>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CleanupError(pub String);

/// Rewrites one finalized line of speech into what was meant, keeping what it
/// said: its numbers, negations, names and code.
pub trait TranscriptCleaner: Send + Sync {
    /// `text` cleaned, in `language` (a code, or "auto"), keeping every term in
    /// `protected` that it holds.
    fn clean<'a>(
        &'a self,
        text: &'a str,
        language: &'a str,
        protected: &'a [String],
    ) -> BoxFuture<'a, Result<String, CleanupError>>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StoreError(pub String);

/// The people the user has named, and the voices of each session's speakers, kept
/// apart from the sessions.
pub trait PeopleStore: Send + Sync {
    /// Everyone, sorted by name.
    fn people(&self) -> Vec<Person>;
    fn save(&self, person: &Person) -> Result<(), StoreError>;
    /// Delete a person: their name and voiceprints.
    fn forget(&self, person_id: &str) -> Result<(), StoreError>;
    /// The voices of a session's speakers, by the label their lines carry.
    fn voices(&self, session_id: &str) -> BTreeMap<String, Vec<f32>>;
    fn keep_voices(
        &self,
        session_id: &str,
        voices: &BTreeMap<String, Vec<f32>>,
    ) -> Result<(), StoreError>;
}

/// One change in a session's append-only log.
pub type Record = Map<String, Value>;

/// Where a session's records go, in order.
pub type RecordSink = Box<dyn FnMut(Record) + Send>;

/// What a session's log tells about writing: once when records stop reaching
/// the file, and once when they do again.
#[derive(Debug, Clone, PartialEq)]
pub enum LogHealth {
    Unsaved {
        session: String,
        path: String,
        detail: String,
    },
    /// `dropped` records were lost past the bound while writes failed.
    Saved {
        session: String,
        path: String,
        dropped: usize,
    },
}

/// Hears a log's [`LogHealth`].
pub type LogAlert = Arc<dyn Fn(LogHealth) + Send + Sync>;

pub struct SessionStorage {
    pub path: String,
    pub bytes: u64,
}

pub trait SessionLog: Send + Sync {
    /// A sink for a new session's records; the first is the session itself.
    /// Records the log cannot write are kept in memory, in order, and written
    /// first once it can; `alert` hears when it cannot and when it can again.
    fn writer(&self, alert: LogAlert) -> RecordSink;
    /// Every stored session's entry in the session index, newest session first
    /// (docs/design.md §8): the one kept for its log while the log is unchanged
    /// and `fresh` holds of it, else the one `entry` makes from the log's
    /// records now, which is kept from then on.
    fn index(
        &self,
        entry: &dyn Fn(&[Record]) -> Value,
        fresh: &dyn Fn(&Value) -> bool,
    ) -> Vec<Value>;
    /// One session's records, or `None` when there is no such session.
    fn read(&self, session_id: &str) -> Option<Vec<Record>>;
    /// A sink that continues an existing session's records.
    fn append_to(&self, session_id: &str, alert: LogAlert) -> Option<RecordSink>;
    fn storage(&self, session_id: &str) -> Option<SessionStorage>;
    fn delete(&self, session_id: &str) -> Result<bool, StoreError>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct HookError(pub String);

/// Runs the commands the user ties to actions, telling each which session it was for.
pub trait Hooks: Send + Sync {
    /// Run `command` for the session `session_id`, titled `title`.
    fn run(
        &self,
        command: String,
        session_id: String,
        title: String,
    ) -> BoxFuture<'static, Result<(), HookError>>;
}

/// Runs the daemon as a background service of the user's session.
pub trait ServiceManager: Send + Sync {
    /// Start the service, with the graphical session it has to reach.
    fn start(&self) -> BoxFuture<'_, anyhow::Result<()>>;
    /// Whether this process runs with administrator rights, which a daemon
    /// to start must not have. Only Windows has such a thing.
    fn elevated(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
    /// What the daemons it started at or after `since` wrote, read when one
    /// did not come up; `None` when there is nothing to read.
    fn output(&self, since: std::time::SystemTime) -> BoxFuture<'_, Option<String>>;
}

/// Ties eco into the user's desktop: what `eco setup` sets up there.
pub trait DesktopIntegration {
    /// What was done, if anything is worth saying; `Err` is a warning: the
    /// desktop config could not be read or written, so eco is not tied in.
    fn integrate(&self) -> Result<Option<String>, String>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WindowError(pub String);

/// The desktop's control of the windows of eco's window processes, each
/// process named by its pid.
pub trait WindowControl: Send + Sync {
    /// Give the keyboard to the window of process `pid`, once it shows.
    fn focus(&self, pid: u32) -> BoxFuture<'static, Result<(), WindowError>>;
    /// Leave the windows of the processes `pids` out of screen sharing, or
    /// show them in it again; while they are left out, so is every window
    /// those processes open later.
    fn hide_from_share(
        &self,
        pids: Vec<u32>,
        hidden: bool,
    ) -> BoxFuture<'static, Result<(), WindowError>>;
    /// What a client that connects is told of the windows: nothing, unless
    /// the windows are controlled through events they read on the socket.
    fn greeting(&self) -> Vec<Value> {
        Vec::new()
    }
}

/// A published release of eco.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release's tag, `v0.5.0`.
    pub tag: String,
    /// The release's page, with its notes.
    pub html_url: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReleaseError(pub String);

/// The releases eco is published as.
pub trait Releases: Send + Sync {
    /// The newest published release.
    fn latest(&self) -> BoxFuture<'static, Result<Release, ReleaseError>>;
    /// The release tagged `tag` (`v0.5.0`).
    fn tagged(&self, tag: String) -> BoxFuture<'static, Result<Release, ReleaseError>>;
}

/// How far an install has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallStage {
    Downloading,
    Verifying,
    #[cfg_attr(
        all(windows, not(test)),
        expect(
            dead_code,
            reason = "the Windows installer installs after eco stops, past these stages"
        )
    )]
    Installing,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InstallError(pub String);

/// Told each stage as an install reaches it.
pub type InstallProgress = Box<dyn Fn(InstallStage) + Send + Sync>;

/// What an install leaves to do.
#[derive(Debug)]
pub enum Installed {
    /// Installed: eco restarts into [`Installer::program`].
    #[cfg_attr(
        all(windows, not(test)),
        expect(
            dead_code,
            reason = "the Windows installer always leaves its package pending"
        )
    )]
    Done,
    /// A verified package that cannot be installed while eco runs.
    #[cfg_attr(
        all(unix, not(test)),
        expect(
            dead_code,
            reason = "only the Windows installer leaves a package pending"
        )
    )]
    Pending(Box<dyn Pending>),
}

/// An install or a removal that waits for eco to stop running.
pub trait Pending: Send + Sync + std::fmt::Debug {
    /// Do it in a process that outlives eco: it stops the daemon, installs
    /// the package and, if the daemon ran, starts eco again; or removes eco.
    /// Returns once that process has started, or, for a removal asked in a
    /// terminal, once it has ended.
    fn hand_off(&self) -> std::io::Result<()>;
}

/// Installs a release of eco over the installed one.
pub trait Installer: Send + Sync {
    /// Download release `tag`'s package (`v0.5.0`), check it against the
    /// release's SHA256SUMS and install it, or leave it [`Installed::Pending`];
    /// nothing is installed when it does not match. Calls `progress` as each
    /// stage starts.
    fn install(
        &self,
        tag: String,
        progress: InstallProgress,
    ) -> BoxFuture<'static, Result<Installed, InstallError>>;

    /// The eco executable an install puts in place.
    fn program(&self) -> PathBuf;

    /// Remove eco: the removal itself, to hand off once the daemon is told to
    /// stop; with `everything`, the config, sessions, people and models too.
    /// There is nothing to download, so it is not a future.
    fn uninstall(&self, everything: bool) -> Box<dyn Pending>;

    /// Remove the installed package, as `eco apply-uninstall` does with the
    /// daemon stopped. The user's files are not its business.
    fn remove(&self) -> BoxFuture<'static, Result<(), InstallError>>;
}

/// How much a notification asks of the user's attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Normal,
    /// It stays until the user closes it, where the desktop allows.
    Critical,
}

/// The desktop's notifications.
pub trait Notifier: Send + Sync {
    /// Show `title` and `body` without waiting for the desktop; a failure is
    /// written to the daemon's log.
    fn notify(&self, title: &str, body: &str, urgency: Urgency);
}

/// A call going on: a meeting app or a call in a browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedCall {
    /// The service the call is in, named as it is: "Zoom", "Google Meet".
    pub app: String,
    /// The call's own title, from its window, cleaned of the browser's suffix.
    pub title: Option<String>,
}

/// Why calls cannot be detected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallDetectError {
    /// The platform has no detector: it says so instead of finding nothing.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    #[error("call detection is not available on this system yet")]
    Unsupported,
}

/// Finds the calls going on now, from the user's audio streams and windows.
pub trait CallDetector: Send + Sync {
    /// The calls active now, none when nothing is going on; `Unsupported` when
    /// the platform has no detector.
    fn active(&self) -> BoxFuture<'static, Result<Vec<DetectedCall>, CallDetectError>>;
}
