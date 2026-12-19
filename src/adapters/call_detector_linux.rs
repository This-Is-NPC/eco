//! Calls going on in Linux: a call app or browser holding a running audio
//! stream in `pw-dump`, matched with the windows `hyprctl clients -j` lists.

use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use serde_json::Value;
use tokio::process::Command;

use crate::ports::{CallDetectError, CallDetector, DetectedCall};

/// The call apps and browsers a stream or window may be, by a word in its
/// name, and how each is named: (word, name).
const APPS: [(&str, &str); 13] = [
    ("zoom", "Zoom"),
    ("teams", "Microsoft Teams"),
    ("discord", "Discord"),
    ("slack", "Slack"),
    ("firefox", "Firefox"),
    ("chrome", "Google Chrome"),
    ("chromium", "Chromium"),
    ("brave", "Brave"),
    ("edge", "Microsoft Edge"),
    ("zen", "Zen"),
    ("vivaldi", "Vivaldi"),
    ("helium", "Helium"),
    ("arc", "Arc"),
];

/// The apps a call happens in without being a call app themselves.
const BROWSERS: [&str; 9] = [
    "Firefox",
    "Google Chrome",
    "Chromium",
    "Brave",
    "Microsoft Edge",
    "Zen",
    "Vivaldi",
    "Helium",
    "Arc",
];

/// What a window title says when a call is in it: (text in the title, the
/// service the call is in). The first that matches names the call.
const CALLS: [(&str, &str); 7] = [
    ("meet.google.com", "Google Meet"),
    ("google meet", "Google Meet"),
    ("zoom meeting", "Zoom"),
    ("microsoft teams", "Microsoft Teams"),
    ("huddle", "Slack"),
    ("slack", "Slack"),
    ("discord", "Discord"),
];

/// The browser names a window title ends with after a dash, stripped from the
/// suggested title.
const BROWSER_SUFFIXES: [&str; 10] = [
    "mozilla firefox",
    "google chrome",
    "chromium",
    "brave",
    "microsoft edge",
    "zen browser",
    "zen",
    "vivaldi",
    "helium",
    "arc",
];

/// A window the compositor lists: what it is and what it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub class: String,
    pub title: String,
}

/// The apps holding a running audio stream in `pw-dump` output, once each.
/// Capture and playback streams both count: a call hears and is heard.
pub fn audio_apps(objects: &[Value]) -> Vec<String> {
    let mut apps: Vec<String> = objects
        .iter()
        .filter(|object| {
            let info = object.get("info");
            let class = info
                .and_then(|info| info.get("props"))
                .and_then(|props| props.get("media.class"))
                .and_then(Value::as_str);
            matches!(class, Some("Stream/Input/Audio" | "Stream/Output/Audio"))
                && info
                    .and_then(|info| info.get("state"))
                    .and_then(Value::as_str)
                    == Some("running")
        })
        .filter_map(|object| {
            let props = object.get("info")?.get("props")?;
            [
                "application.name",
                "application.process.binary",
                "node.name",
            ]
            .iter()
            .find_map(|field| props.get(*field).and_then(Value::as_str))
            .filter(|name| !name.is_empty())
            .map(String::from)
        })
        .collect();
    apps.sort();
    apps.dedup();
    apps
}

/// The windows `hyprctl clients -j` lists that show: mapped ones with a title.
pub fn parse_clients(clients: &[Value]) -> Vec<Client> {
    clients
        .iter()
        .filter(|client| client.get("mapped").and_then(Value::as_bool) != Some(false))
        .filter_map(|client| {
            let title = client.get("title")?.as_str()?.trim();
            if title.is_empty() {
                return None;
            }
            let class = client
                .get("class")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(Client {
                class: class.into(),
                title: title.into(),
            })
        })
        .collect()
}

/// The calls going on: each call app holding a stream, and each browser with a
/// stream whose window shows a call in it.
pub fn detect(streams: &[String], windows: &[Client]) -> Vec<DetectedCall> {
    let mut found: Vec<DetectedCall> = Vec::new();
    for stream in streams {
        let Some(app) = known(stream) else { continue };
        if BROWSERS.contains(&app) {
            found.extend(windows.iter().filter_map(browser_call));
        } else {
            found.push(DetectedCall {
                app: app.into(),
                title: window_title(app, windows),
            });
        }
    }
    found.sort_by(|a, b| {
        (a.app.as_str(), a.title.as_deref()).cmp(&(b.app.as_str(), b.title.as_deref()))
    });
    found.dedup();
    found
}

/// The call app or browser `name` is, by a word in it.
fn known(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    APPS.iter()
        .find(|(word, _)| words.contains(word))
        .map(|(_, label)| *label)
}

/// The call a browser window shows, if it shows one: a call indicator in its
/// title, under the browser's own name cleaned off.
fn browser_call(window: &Client) -> Option<DetectedCall> {
    if !known(&window.class).is_some_and(|app| BROWSERS.contains(&app)) {
        return None;
    }
    let lower = window.title.to_lowercase();
    let app = CALLS
        .iter()
        .find(|(indicator, _)| lower.contains(indicator))?
        .1;
    Some(DetectedCall {
        app: app.into(),
        title: Some(clean_title(&window.title)).filter(|title| !title.is_empty()),
    })
}

/// The title of the window of `app`, if one is open: one of its class first,
/// then one whose title names it.
fn window_title(app: &str, windows: &[Client]) -> Option<String> {
    let window = windows
        .iter()
        .find(|window| known(&window.class) == Some(app))
        .or_else(|| {
            windows
                .iter()
                .find(|window| known(&window.title) == Some(app))
        })?;
    Some(clean_title(&window.title)).filter(|title| !title.is_empty())
}

/// `title` without the trailing browser name a browser window ends with.
pub fn clean_title(title: &str) -> String {
    let title = title.trim();
    for separator in [" - ", " — ", " – ", " | "] {
        let Some((before, after)) = title.rsplit_once(separator) else {
            continue;
        };
        let suffix = after.trim().to_lowercase();
        let browser = BROWSER_SUFFIXES
            .iter()
            .any(|browser| suffix == *browser || suffix.starts_with(&format!("{browser} ")));
        if browser {
            return before.trim().to_string();
        }
    }
    title.to_string()
}

/// The Linux detector: the programs that list audio streams and windows.
pub struct LinuxCalls {
    pw_dump: PathBuf,
    hyprctl: PathBuf,
}

impl Default for LinuxCalls {
    fn default() -> Self {
        Self::new("pw-dump".into(), "hyprctl".into())
    }
}

impl LinuxCalls {
    pub fn new(pw_dump: PathBuf, hyprctl: PathBuf) -> Self {
        Self { pw_dump, hyprctl }
    }

    /// The calls going on now; a program that is missing or fails lists
    /// nothing, never an error: a call app is still found without windows.
    async fn calls(&self) -> Vec<DetectedCall> {
        let objects = json_of(&self.pw_dump, &[]).await;
        let clients = json_of(&self.hyprctl, &["clients", "-j"]).await;
        detect(&audio_apps(&objects), &parse_clients(&clients))
    }
}

impl CallDetector for LinuxCalls {
    fn active(&self) -> BoxFuture<'static, Result<Vec<DetectedCall>, CallDetectError>> {
        let calls = Self::new(self.pw_dump.clone(), self.hyprctl.clone());
        Box::pin(async move { Ok(calls.calls().await) })
    }
}

/// The JSON array `program` with `args` prints, or nothing when it cannot run
/// or does not print one.
async fn json_of(program: &Path, args: &[&str]) -> Vec<Value> {
    let output = Command::new(program)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .await;
    output
        .ok()
        .and_then(|output| serde_json::from_slice(&output.stdout).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::adapters::fake_program::fake_program;

    fn stream(class: &str, state: &str, app: &str) -> Value {
        json!({"info": {"state": state, "props": {"media.class": class, "application.name": app}}})
    }

    fn client(class: &str, title: &str) -> Value {
        json!({"class": class, "title": title, "mapped": true})
    }

    fn call(app: &str, title: Option<&str>) -> DetectedCall {
        DetectedCall {
            app: app.into(),
            title: title.map(String::from),
        }
    }

    #[test]
    fn only_running_audio_streams_name_their_app_once() {
        let apps = audio_apps(&[
            stream("Stream/Input/Audio", "running", "Firefox"),
            stream("Stream/Output/Audio", "running", "Firefox"),
            stream("Stream/Output/Audio", "idle", "Zoom"),
            stream("Audio/Source", "running", "Microphone"),
            stream("Stream/Output/Audio", "running", "Spotify"),
            json!({"type": "PipeWire:Interface:Link"}),
        ]);
        assert_eq!(apps, ["Firefox", "Spotify"]);
    }

    #[test]
    fn a_stream_falls_back_to_its_binary_then_its_node_name() {
        let objects = [
            json!({"info": {"state": "running", "props": {"media.class": "Stream/Input/Audio", "application.process.binary": "zoom"}}}),
            json!({"info": {"state": "running", "props": {"media.class": "Stream/Input/Audio", "node.name": "discord"}}}),
            json!({"info": {"state": "running", "props": {"media.class": "Stream/Input/Audio"}}}),
        ];
        assert_eq!(audio_apps(&objects), ["discord", "zoom"]);
    }

    #[test]
    fn unmapped_and_untitled_windows_are_skipped() {
        let windows = parse_clients(&[
            client("firefox", "Daily - Google Meet"),
            json!({"class": "zoom", "title": "Zoom Meeting", "mapped": false}),
            client("zoom", "  "),
        ]);
        assert_eq!(
            windows,
            [Client {
                class: "firefox".into(),
                title: "Daily - Google Meet".into()
            }]
        );
    }

    #[test]
    fn a_browser_stream_with_a_call_window_names_the_service_and_the_title() {
        let windows = parse_clients(&[
            client("firefox", "Daily sync - Google Meet - Mozilla Firefox"),
            client("firefox", "Daily sync - Google Meet - Mozilla Firefox"),
        ]);
        assert_eq!(
            detect(&["Firefox".into()], &windows),
            [call("Google Meet", Some("Daily sync - Google Meet"))]
        );
        let huddle = parse_clients(&[client("firefox", "Huddle | Acme - Mozilla Firefox")]);
        assert_eq!(
            detect(&["Firefox".into()], &huddle),
            [call("Slack", Some("Huddle | Acme"))]
        );
    }

    #[test]
    fn a_browser_stream_without_a_call_window_is_no_call() {
        let windows = parse_clients(&[client("firefox", "YouTube - Mozilla Firefox")]);
        assert_eq!(detect(&["Firefox".into()], &windows), []);
        let slack = parse_clients(&[client("Slack", "Slack | general")]);
        assert_eq!(
            detect(&["Firefox".into()], &slack),
            [],
            "a call app's window is no browser call"
        );
    }

    #[test]
    fn a_call_app_is_found_from_its_stream_even_without_hyprctl() {
        assert_eq!(
            detect(&["Zoom".into(), "Microsoft Teams".into()], &[]),
            [call("Microsoft Teams", None), call("Zoom", None)]
        );
        let windows = parse_clients(&[client("zoom", "Zoom Meeting")]);
        assert_eq!(
            detect(&["Zoom".into()], &windows),
            [call("Zoom", Some("Zoom Meeting"))]
        );
    }

    #[test]
    fn a_stream_that_is_no_call_app_is_ignored() {
        let windows = parse_clients(&[client("firefox", "Google Meet")]);
        assert_eq!(detect(&["Spotify".into()], &windows), []);
    }

    #[test]
    fn the_browser_suffix_is_stripped_from_a_title() {
        let cases = [
            ("Daily - Google Chrome", "Daily"),
            ("Daily — Mozilla Firefox", "Daily"),
            ("Daily – Brave", "Daily"),
            ("Daily | Vivaldi", "Daily"),
            ("Daily - Zen Browser", "Daily"),
            ("Daily - Microsoft Edge", "Daily"),
            ("Daily - Helium", "Daily"),
            ("Daily - Arc", "Daily"),
            ("Daily - Some App", "Daily - Some App"),
            ("Daily", "Daily"),
        ];
        for (title, clean) in cases {
            assert_eq!(clean_title(title), clean, "{title}");
        }
    }

    #[tokio::test]
    async fn the_streams_and_windows_are_read_from_pw_dump_and_hyprctl() {
        let dir = tempfile::tempdir().unwrap();
        let pw_dump = fake_program(
            dir.path(),
            "pw-dump",
            r#"echo '[{"info":{"state":"running","props":{"media.class":"Stream/Output/Audio","application.name":"Firefox"}}}]'"#,
        );
        let calls = dir.path().join("calls");
        let hyprctl = fake_program(
            dir.path(),
            "hyprctl",
            &format!(
                r#"printf '%s\n' "$*" > '{calls}'
echo '[{{"class":"firefox","title":"Standup - Google Meet - Mozilla Firefox","mapped":true}}]'"#,
                calls = calls.display()
            ),
        );
        let detector = LinuxCalls::new(pw_dump, hyprctl);
        assert_eq!(
            detector.active().await.unwrap(),
            [call("Google Meet", Some("Standup - Google Meet"))]
        );
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap().trim(),
            "clients -j"
        );
    }

    #[tokio::test]
    async fn missing_or_broken_programs_find_no_calls() {
        let dir = tempfile::tempdir().unwrap();
        let detector = LinuxCalls::new(dir.path().join("gone"), dir.path().join("gone"));
        assert_eq!(detector.active().await.unwrap(), []);
        let broken = fake_program(dir.path(), "broken", "echo 'not json'; exit 1");
        let detector = LinuxCalls::new(broken.clone(), broken);
        assert_eq!(detector.active().await.unwrap(), []);
    }
}
