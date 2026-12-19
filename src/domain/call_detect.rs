//! Automatic call detection, opt-in: one prompt per call, and never a session.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::domain::transcribers::Listening;
use crate::ports::{CallDetectError, CallDetector, DetectedCall};

/// How often calls are looked for while detection runs.
pub const POLL: Duration = Duration::from_secs(3);

/// How long a call stays quiet after it ends, or after its prompt, so a
/// flickering stream or a re-poll never prompts twice.
pub const COOLDOWN: Duration = Duration::from_secs(5 * 60);

/// What a detected call prompts: the service and its suggested title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallPrompt {
    pub app: String,
    pub title: Option<String>,
}

/// What a call is told apart by: the app it is in. A browser's call changing
/// meeting, or its window title changing, is the same call going on.
type Key = String;

fn key(call: &DetectedCall) -> Key {
    call.app.clone()
}

/// Which detected calls deserve a prompt, and when: one per call, none while
/// a session records, and a cooldown after each.
#[derive(Default)]
pub struct CallDetect {
    /// `[ui] detect_calls`; off, nothing prompts.
    on: bool,
    /// The call going on now, by key, and whether its prompt was settled.
    active: Option<(Key, bool)>,
    /// When a key may prompt again, after its call ended or prompted.
    quiet_until: BTreeMap<Key, Instant>,
}

impl CallDetect {
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.active = None;
        }
    }

    /// The prompt the calls going on at `now` deserve: the one call chosen,
    /// the first by name, prompts once, and never while `recording` or in its
    /// cooldown. It starts nothing.
    pub fn poll(
        &mut self,
        now: Instant,
        calls: &[DetectedCall],
        recording: bool,
    ) -> Option<CallPrompt> {
        if !self.on {
            return None;
        }
        self.quiet_until.retain(|_, until| *until > now);
        let chosen = calls.iter().min_by(|a, b| key(a).cmp(&key(b)));
        let current = chosen.map(key);
        if self.active.as_ref().map(|(key, _)| key.clone()) != current {
            if let Some((previous, _)) = self.active.take() {
                self.quiet_until.insert(previous, now + COOLDOWN);
            }
            self.active = current.map(|key| (key, false));
        }
        let (active, settled) = self.active.as_mut()?;
        if *settled {
            return None;
        }
        *settled = true;
        if recording || self.quiet_until.contains_key(active) {
            return None;
        }
        chosen.map(|call| CallPrompt {
            app: call.app.clone(),
            title: call.title.clone(),
        })
    }
}

/// Look for calls every `POLL` while it runs, prompting once for each new one
/// through `prompt`, and report a detector the platform does not have once
/// through `report`. It starts, records and transcribes nothing.
pub async fn watch(
    detector: Arc<dyn CallDetector>,
    recording: watch::Receiver<BTreeSet<Listening>>,
    prompt: Arc<dyn Fn(CallPrompt) + Send + Sync>,
    report: Arc<dyn Fn(CallDetectError) + Send + Sync>,
) {
    let mut detect = CallDetect::default();
    detect.set_on(true);
    loop {
        match detector.active().await {
            Ok(calls) => {
                let recording = !recording.borrow().is_empty();
                if let Some(found) = detect.poll(Instant::now(), &calls, recording) {
                    prompt(found);
                }
            }
            Err(unsupported) => {
                report(unsupported);
                return;
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use tokio::task::JoinHandle;
    use tokio::time::advance;

    use super::*;

    /// A detector a test answers for, counting how often it is asked.
    #[derive(Default)]
    struct Calls {
        answer: Mutex<Answer>,
        asked: Mutex<u32>,
    }

    #[derive(Default, Clone)]
    enum Answer {
        #[default]
        None,
        Calls(Vec<DetectedCall>),
        Unsupported,
    }

    impl Calls {
        fn going_on(&self, calls: &[(&str, Option<&str>)]) {
            *self.answer.lock().unwrap() = Answer::Calls(
                calls
                    .iter()
                    .map(|(app, title)| DetectedCall {
                        app: (*app).into(),
                        title: title.map(String::from),
                    })
                    .collect(),
            );
        }
        fn gone(&self) {
            *self.answer.lock().unwrap() = Answer::None;
        }
        fn unsupported(&self) {
            *self.answer.lock().unwrap() = Answer::Unsupported;
        }
        fn asked(&self) -> u32 {
            *self.asked.lock().unwrap()
        }
    }

    impl CallDetector for Calls {
        fn active(&self) -> BoxFuture<'static, Result<Vec<DetectedCall>, CallDetectError>> {
            *self.asked.lock().unwrap() += 1;
            let answer = self.answer.lock().unwrap().clone();
            Box::pin(async move {
                match answer {
                    Answer::None => Ok(Vec::new()),
                    Answer::Calls(calls) => Ok(calls),
                    Answer::Unsupported => Err(CallDetectError::Unsupported),
                }
            })
        }
    }

    /// A running watch with its fakes and what it showed and reported.
    struct Watched {
        detector: Arc<Calls>,
        recording: watch::Sender<BTreeSet<Listening>>,
        shown: Arc<Mutex<Vec<CallPrompt>>>,
        reported: Arc<Mutex<Vec<CallDetectError>>>,
        task: JoinHandle<()>,
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn watched() -> Watched {
        let detector = Arc::new(Calls::default());
        let (recording, heard) = watch::channel(BTreeSet::new());
        let shown: Arc<Mutex<Vec<CallPrompt>>> = Arc::default();
        let reported: Arc<Mutex<Vec<CallDetectError>>> = Arc::default();
        let prompt = {
            let shown = Arc::clone(&shown);
            Arc::new(move |found: CallPrompt| shown.lock().unwrap().push(found))
        };
        let report = {
            let reported = Arc::clone(&reported);
            Arc::new(move |why: CallDetectError| reported.lock().unwrap().push(why))
        };
        let calls: Arc<dyn CallDetector> = detector.clone();
        let task = tokio::spawn(watch(calls, heard, prompt, report));
        Watched {
            detector,
            recording,
            shown,
            reported,
            task,
        }
    }

    impl Watched {
        fn show(&self, calls: &[(&str, Option<&str>)]) {
            self.detector.going_on(calls);
        }
        fn stop_call(&self) {
            self.detector.gone();
        }
        fn record(&self, recording: bool) {
            let heard = recording.then(|| Listening {
                model: "w".into(),
                language: "pt".into(),
            });
            self.recording.send_replace(heard.into_iter().collect());
        }
        fn shown(&self) -> Vec<CallPrompt> {
            self.shown.lock().unwrap().clone()
        }
        fn reported(&self) -> Vec<CallDetectError> {
            self.reported.lock().unwrap().clone()
        }
        /// Run what is due now, or after `after`: the task polls, then waits.
        async fn turn(&self, after: Duration) {
            tokio::task::yield_now().await;
            advance(after).await;
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_prompted_while_off() {
        let mut detect = CallDetect::default();
        let now = Instant::now();
        let call = DetectedCall {
            app: "Zoom".into(),
            title: None,
        };
        assert_eq!(detect.poll(now, std::slice::from_ref(&call), false), None);
        detect.set_on(true);
        assert_eq!(
            detect.poll(now, &[call], false),
            Some(CallPrompt {
                app: "Zoom".into(),
                title: None
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_prompts_once_for_its_whole_duration() {
        let watched = watched();
        watched.show(&[("Zoom", Some("Standup"))]);
        watched.turn(POLL).await;
        assert_eq!(
            watched.shown(),
            [CallPrompt {
                app: "Zoom".into(),
                title: Some("Standup".into())
            }]
        );
        // Its title changing is the same call still going on.
        watched.show(&[("Zoom", Some("Standup (2)"))]);
        for _ in 0..5 {
            watched.turn(POLL).await;
        }
        assert_eq!(watched.shown().len(), 1);
        assert_eq!(watched.reported(), []);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flicker_or_repeat_within_the_cooldown_prompts_no_again() {
        let watched = watched();
        watched.show(&[("Zoom", None)]);
        watched.turn(POLL).await;
        assert_eq!(watched.shown().len(), 1);
        watched.stop_call();
        watched.turn(POLL).await;
        watched.show(&[("Zoom", None)]);
        watched.turn(POLL).await;
        assert_eq!(watched.shown().len(), 1, "a flicker prompts nothing");
        // Another call app prompts right away: only the same call is quiet.
        watched.show(&[("Discord", None)]);
        watched.turn(POLL).await;
        assert_eq!(watched.shown().len(), 2);
        // After the cooldown the first call may prompt again.
        watched.stop_call();
        watched.turn(COOLDOWN + POLL).await;
        watched.show(&[("Zoom", None)]);
        watched.turn(POLL).await;
        assert_eq!(watched.shown().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_session_suppresses_the_prompt() {
        let watched = watched();
        watched.record(true);
        watched.show(&[("Discord", None)]);
        watched.turn(POLL).await;
        assert_eq!(watched.shown(), []);
        watched.record(false);
        watched.turn(POLL).await;
        assert_eq!(
            watched.shown(),
            [],
            "a call seen while recording is settled"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_prompt_names_one_call_when_several_are_going_on() {
        let watched = watched();
        watched.show(&[("Zoom", None), ("Discord", None)]);
        watched.turn(POLL).await;
        assert_eq!(
            watched.shown(),
            [CallPrompt {
                app: "Discord".into(),
                title: None
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unsupported_platform_is_reported_once_and_no_longer_asked() {
        let watched = watched();
        watched.detector.unsupported();
        watched.turn(POLL).await;
        assert_eq!(watched.reported(), [CallDetectError::Unsupported]);
        let asked = watched.detector.asked();
        watched.turn(Duration::from_secs(30)).await;
        assert_eq!(watched.detector.asked(), asked);
    }
}
