//! eco — voice sessions with an AI beside them, for Omarchy. The daemon: capture, VAD,
//! transcription, sessions and the LLM, served to the QML overlay over a Unix socket.

mod adapters;
mod apply;
mod automatic;
mod bench;
mod cli;
mod config;
mod doctor;
mod domain;
mod import;
mod installer;
mod lifecycle;
mod paths;
mod ports;
mod presets;
mod session;
mod setup;
mod shortcuts;
mod skill;

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::adapters::control_socket::Address;
use crate::adapters::credentials;
// What runs the daemon in the background: the systemd user service, the
// launchd agent on macOS, or on Windows a process of the user's own
// (docs/design.md §15).
#[cfg(target_os = "macos")]
use crate::adapters::service_launchd::LaunchAgent as PlatformService;
#[cfg(target_os = "linux")]
use crate::adapters::service_systemd::SystemdUser as PlatformService;
#[cfg(windows)]
use crate::adapters::service_windows::BackgroundProcess as PlatformService;

#[derive(Debug, Parser)]
#[command(
    name = "eco",
    version,
    about = "Voice sessions with an AI beside them, for Omarchy"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Download the models, load the Hyprland rules and keep the agent skill current.
    Setup {
        /// Also publish the `eco` skill to these agent harnesses: agents, claude-code.
        #[arg(long, value_delimiter = ',')]
        harnesses: Vec<String>,
    },
    /// Start the daemon service and open its window, or bring the open one forward; a daemon of another eco is restarted.
    Start {
        /// Do not open the overlay.
        #[arg(long)]
        headless: bool,
    },
    /// Stop the running daemon.
    Stop,
    /// Restart the daemon and reopen its window if it was visible.
    Restart,
    /// Install the latest release when it is newer, or the one named; a running
    /// daemon installs it and restarts once no session records.
    Update {
        /// The release to install, e.g. 0.5.0; an older one too.
        #[arg(long)]
        version: Option<String>,
        /// Only say whether a newer release is out.
        #[arg(long, conflicts_with = "version")]
        check: bool,
    },
    /// Remove eco and keep the user's data, or with --everything delete it too: the
    /// config, sessions, people and models. Refused while a session records.
    Uninstall {
        /// Also delete the config, sessions, people and models.
        #[arg(long)]
        everything: bool,
    },
    /// Print the installed version, the running daemon's and the newest release's, as JSON.
    Version,
    /// Check that eco is installed, set up and running; prints each check as
    /// JSON and exits non-zero when one fails.
    Doctor,
    /// Show whether the daemon is running.
    Status {
        /// Fail if the daemon is running a different executable.
        #[arg(long, hide = true)]
        expect_current_exe: bool,
        /// Exit nonzero when the overlay is closed.
        #[arg(long, hide = true)]
        window_open: bool,
    },
    /// Run the daemon in the foreground (used by the user service and development).
    #[command(hide = true)]
    Daemon {
        /// 16 kHz mono WAV used instead of capture.
        #[arg(long)]
        replay: Option<PathBuf>,
        /// Do not open the overlay.
        #[arg(long)]
        headless: bool,
        /// Keep sessions only in memory.
        #[arg(long)]
        no_save: bool,
    },
    /// Start the daemon in the background, its output in the daemon log, and return (run by `eco start`).
    #[cfg(windows)]
    #[command(hide = true)]
    Detach,
    /// Install the downloaded update package with the daemon stopped, then start eco again (run by `eco update` and the daemon).
    #[cfg(windows)]
    #[command(hide = true)]
    ApplyUpdate {
        package: PathBuf,
        /// Its SHA-256, the 64 hex digits the release's SHA256SUMS names it by.
        #[arg(value_parser = sha256)]
        sha256: [u8; 32],
    },
    /// Remove eco with the daemon stopped, and the user's data too (run by `eco uninstall` and the daemon).
    #[command(hide = true)]
    ApplyUninstall {
        #[arg(long)]
        everything: bool,
    },
    /// Tell the speakers of the regions on stdin apart (run by the daemon on import).
    #[command(hide = true)]
    Diarize { model: PathBuf },
    /// Print the usage spec (KDL) that docs/cli.md and the shell completions are generated from.
    #[command(hide = true)]
    Usage,
    /// List the names a model's key can come from, or keep a key in the Windows
    /// Credential Manager (set and remove are Windows only).
    Key {
        #[command(subcommand)]
        action: KeyCommand,
    },
    /// Measure what docs/benchmarks.md reports.
    Bench {
        #[command(subcommand)]
        target: Bench,
    },
    /// List stored sessions, newest first, as JSON.
    Sessions {
        /// Only sessions of this kind.
        #[arg(long)]
        kind: Option<String>,
        /// Only sessions linked to this person id.
        #[arg(long)]
        person: Option<String>,
        /// Only sessions with this tag (any case).
        #[arg(long)]
        tag: Option<String>,
        /// Only sessions whose title, tags, lines, notes or answers hold this text (any case or accents).
        #[arg(long)]
        search: Option<String>,
    },
    /// Show a session's summary and timeline.
    Show { id: String },
    /// Permanently delete a paused or ended session.
    Delete { id: String },
    /// Give a session a new title and/or kind.
    Rename {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        kind: Option<String>,
    },
    /// Ask a session a question and wait for the answer.
    Ask {
        id: String,
        #[arg(required = true, trailing_var_arg = true)]
        question: Vec<String>,
    },
    /// Run a configured action on a session and wait for the answer.
    Action { id: String, name: String },
    /// Translate a session's lines and answers below each one, into a language from now on.
    #[command(group(clap::ArgGroup::new("into").required(true)))]
    Translate {
        id: String,
        /// The language code to translate into (en, pt, ja…), other than the session's own.
        #[arg(long, group = "into")]
        lang: Option<String>,
        /// Stop translating this session.
        #[arg(long, group = "into")]
        off: bool,
    },
    /// Run the hook of the action that gave an answer (its id in `eco show`) and wait for it.
    Send { id: String, answer: String },
    /// Keep a note in a session: a fact later answers use, not a question.
    Note {
        id: String,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Print a session's transcript as WebVTT, or the whole session as Markdown, e.g. `eco export <id> --format md > session.md`.
    Export {
        id: String,
        /// The document's format: vtt (the default) or md
        #[arg(long, default_value = "vtt", value_parser = ["vtt", "md"])]
        format: String,
    },
    /// Say who a speaker of a session is (its label, as `eco show` lists it).
    #[command(group(clap::ArgGroup::new("who").required(true)))]
    Speaker {
        id: String,
        label: String,
        /// Their name: the known person called that, or a new one.
        #[arg(long, group = "who")]
        name: Option<String>,
        /// A known person, by id (see `eco people`).
        #[arg(long, group = "who")]
        person: Option<String>,
        /// No one: the speaker goes back to their label, or eco's guess of who they are is cleared.
        #[arg(long, group = "who")]
        clear: bool,
    },
    /// Assign one line or every speaker in a session to a person.
    Assign {
        id: String,
        #[command(subcommand)]
        target: AssignTarget,
    },
    /// Link a person to a session, independently of speaker identification.
    #[command(group(clap::ArgGroup::new("participant").required(true)))]
    Participant {
        id: String,
        #[arg(long, group = "participant")]
        name: Option<String>,
        #[arg(long, group = "participant")]
        person: Option<String>,
        #[arg(long, group = "participant")]
        remove: Option<String>,
    },
    /// Show or change which context slots a session has on.
    Context {
        id: String,
        /// Turn this context slot on (repeatable).
        #[arg(long)]
        add: Vec<String>,
        /// Turn this context slot off (repeatable).
        #[arg(long)]
        remove: Vec<String>,
    },
    /// Change one line of a session, named by who said it and its `at` (see `eco show`).
    #[command(group(clap::ArgGroup::new("change").required(true)))]
    Line {
        id: String,
        who: String,
        at: f64,
        /// Remove it: it leaves the session, its context and its export.
        #[arg(long, group = "change")]
        remove: bool,
        /// Its corrected text.
        #[arg(long, group = "change")]
        text: Option<String>,
        /// Merge it with the line `who` said at `at` (see `eco show`): one line, their texts in time order, at the time and speaker of the earlier.
        #[arg(long, group = "change", value_name = "WHO@AT", value_parser = line_named)]
        merge: Option<(String, f64)>,
        /// Split it before this character: the rest becomes a new line of the same speaker right below.
        #[arg(long, group = "change", value_name = "OFFSET")]
        split: Option<usize>,
    },
    /// The tags that group sessions, several per session.
    Tag {
        #[command(subcommand)]
        action: TagCommand,
    },
    /// The people linked to sessions; without a subcommand, list them.
    People {
        #[command(subcommand)]
        action: Option<PeopleCommand>,
    },
    /// Do what a shortcut does, on the newest eco window or the session shown; returns once the daemon has read it.
    Window {
        #[command(subcommand)]
        action: WindowCommand,
    },
    /// Import an audio or video file into a new session.
    Import {
        path: PathBuf,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        language: Option<String>,
        /// Who the file is heard as; the user by default.
        #[arg(long)]
        participant: Option<String>,
        /// When the recording began, local time: YYYY-MM-DDTHH:MM[:SS]. By default
        /// the date the file was recorded with, else when it last changed.
        #[arg(long, value_parser = cli::local_date)]
        date: Option<f64>,
        /// Return once the import starts instead of when it ends.
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AssignTarget {
    /// Assign exactly one transcript line.
    #[command(group(clap::ArgGroup::new("person_choice").required(true)))]
    Line {
        who: String,
        at: f64,
        #[arg(long, group = "person_choice")]
        person: Option<String>,
        #[arg(long, group = "person_choice")]
        name: Option<String>,
    },
    /// Assign all speech lines in the session.
    #[command(group(clap::ArgGroup::new("person_choice").required(true)))]
    All {
        #[arg(long, group = "person_choice")]
        person: Option<String>,
        #[arg(long, group = "person_choice")]
        name: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum KeyCommand {
    /// The names, never the keys, a model's key can come from: the daemon's ECO_
    /// and provider variables, the Credential Manager's eco:<name> (null off
    /// Windows) and omapass's accounts (null without omapass).
    List,
    #[command(flatten)]
    Change(KeyChange),
}

#[derive(Debug, Subcommand)]
enum KeyChange {
    /// Store a key as the credential eco:<name>, which a secret names with
    /// `credential`; typed hidden, or read from stdin when it is not a terminal.
    Set { name: String },
    /// Delete the credential eco:<name>.
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
enum PeopleCommand {
    /// Link named live speakers from older sessions to people.
    Adopt,
    /// Keep a new person by a name no one has yet.
    Add { name: String },
    /// Rename a person in every session that names them.
    Rename { id: String, name: String },
    /// `from` is the same person as `into`: merge their voices and sessions.
    Merge { into: String, from: String },
    /// Delete a person and the voices kept for them; sessions keep the name.
    Forget { id: String },
}

#[derive(Debug, Subcommand)]
enum TagCommand {
    /// Every tag, with how many sessions carry it.
    List,
    /// Tag a session; a tag another session has keeps the case it was first written in.
    Add { id: String, tag: String },
    /// Take a tag off a session.
    Remove { id: String, tag: String },
    /// Rename a tag in every session; renaming it to another tag joins the two.
    Rename { from: String, to: String },
    /// Take a tag off every session.
    Delete { tag: String },
}

#[derive(Debug, Subcommand)]
enum WindowCommand {
    /// Give the keyboard to the newest eco window, opening one when none is open.
    Focus,
    /// Open or close the settings, and give the window the keyboard.
    Config,
    /// Open the dialog that starts a session, and give the window the keyboard.
    New,
    /// List the sessions when no session is on screen, and give the window the keyboard.
    Sessions,
    /// Open the import dialog, with this file filled in, and give the window the keyboard.
    Import { path: Option<PathBuf> },
    /// Run a configured action on the session shown; its answer shows in the window.
    Action { name: String },
    /// Pause the session shown if it records, else resume it.
    Toggle,
}

// One value is parsed per run, so the size of its largest variant costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
enum Bench {
    /// Time to first token of candidate models on OpenRouter (needs OPENROUTER_API_KEY).
    Llm,
    /// Diarization error rate over recordings with reference RTTMs.
    Diarization {
        /// Directory of `<name>.wav` (16 kHz mono) with `<name>.rttm` and optional `<name>.uem`.
        dir: PathBuf,
        /// File naming the recordings to run, one per line.
        #[arg(long)]
        list: Option<PathBuf>,
        /// Speaker embedding model (ONNX); the one `eco setup` downloads by default.
        #[arg(long)]
        model: Option<PathBuf>,
        /// New-speaker thresholds to compare, e.g. 0.4,0.5,0.6.
        #[arg(long, value_delimiter = ',', default_value = "0.7")]
        threshold: Vec<f32>,
        /// Merge distances to compare, e.g. 0.3,0.4.
        #[arg(long, value_delimiter = ',', default_value = "0.3")]
        merge: Vec<f32>,
        /// Smallest shares of the speech a speaker may hold, to compare, e.g. 0.01,0.02.
        #[arg(long, value_delimiter = ',', default_value = "0.02")]
        min_share: Vec<f32>,
        /// Windows heard before a small speaker is folded into a larger one, to compare.
        #[arg(long, value_delimiter = ',', default_value = "120")]
        settle: Vec<usize>,
        /// Distances at which the speech heard is clustered again, to compare.
        #[arg(long, value_delimiter = ',', default_value = "0.5")]
        recluster: Vec<f32>,
        /// Windows of speech heard between two re-clusters, to compare.
        #[arg(long, value_delimiter = ',', default_value = "400")]
        every: Vec<usize>,
        /// Hours of speech to measure the cost of re-clustering over, from the recordings repeated.
        #[arg(long)]
        stack: Option<f64>,
        /// Seconds forgiven around reference boundaries, half on each side.
        #[arg(long, default_value_t = 0.0)]
        collar: f64,
        /// Directory to write eco's turns to as `<name>.rttm` (first combination).
        #[arg(long)]
        output: Option<PathBuf>,
        /// Directory to write each recording's window embeddings to as `<name>.emb`.
        #[arg(long)]
        dump: Option<PathBuf>,
    },
    /// How safely people are named by voice across AMI meeting series.
    People {
        /// Directory of AMI `<series><a–d>.wav` with their `.rttm`.
        dir: PathBuf,
        /// Series whose meetings a–d hold the same people.
        #[arg(
            long,
            value_delimiter = ',',
            default_value = "ES2004,IS1009,TS3003,EN2002"
        )]
        series: Vec<String>,
    },
}

/// What `eco` runs for the command it was given.
enum Run {
    SetUp {
        harnesses: Vec<String>,
    },
    Start {
        show_window: bool,
    },
    Stop,
    Restart,
    Update {
        version: Option<String>,
        check: bool,
    },
    Uninstall {
        everything: bool,
    },
    Version,
    Doctor,
    Status {
        expect_current_exe: bool,
        window_open: bool,
    },
    Daemon {
        replay: Option<PathBuf>,
        headless: bool,
        save_sessions: bool,
    },
    #[cfg(windows)]
    Detach,
    #[cfg(windows)]
    ApplyUpdate {
        package: PathBuf,
        sha256: [u8; 32],
    },
    ApplyUninstall {
        everything: bool,
    },
    Diarize {
        model: PathBuf,
    },
    Usage,
    Key(KeyChange),
    BenchLlm,
    BenchDiarization(bench::diarization::Options),
    BenchPeople {
        dir: PathBuf,
        series: Vec<String>,
    },
    /// A request to the running daemon.
    Client(cli::Request),
}

impl From<Command> for Run {
    fn from(command: Command) -> Self {
        let request = match command {
            Command::Setup { harnesses } => return Run::SetUp { harnesses },
            Command::Start { headless } => {
                return Run::Start {
                    show_window: !headless,
                };
            }
            Command::Stop => return Run::Stop,
            Command::Restart => return Run::Restart,
            Command::Update { version, check } => return Run::Update { version, check },
            Command::Uninstall { everything } => return Run::Uninstall { everything },
            Command::Version => return Run::Version,
            Command::Doctor => return Run::Doctor,
            Command::Status {
                expect_current_exe,
                window_open,
            } => {
                return Run::Status {
                    expect_current_exe,
                    window_open,
                };
            }
            Command::Daemon {
                replay,
                headless,
                no_save,
            } => {
                return Run::Daemon {
                    replay,
                    headless,
                    save_sessions: !no_save,
                };
            }
            #[cfg(windows)]
            Command::Detach => return Run::Detach,
            #[cfg(windows)]
            Command::ApplyUpdate { package, sha256 } => {
                return Run::ApplyUpdate { package, sha256 };
            }
            Command::ApplyUninstall { everything } => return Run::ApplyUninstall { everything },
            Command::Diarize { model } => return Run::Diarize { model },
            Command::Usage => return Run::Usage,
            Command::Key {
                action: KeyCommand::Change(change),
            } => return Run::Key(change),
            Command::Key {
                action: KeyCommand::List,
            } => cli::Request::Keys,
            Command::Bench { target } => {
                return match target {
                    Bench::Llm => Run::BenchLlm,
                    Bench::Diarization {
                        dir,
                        list,
                        model,
                        threshold,
                        merge,
                        min_share,
                        settle,
                        recluster,
                        every,
                        stack,
                        collar,
                        output,
                        dump,
                    } => Run::BenchDiarization(bench::diarization::Options {
                        dir,
                        list,
                        model,
                        thresholds: threshold,
                        merges: merge,
                        min_shares: min_share,
                        settles: settle,
                        reclusters: recluster,
                        everys: every,
                        stack,
                        collar,
                        output,
                        dump,
                    }),
                    Bench::People { dir, series } => Run::BenchPeople { dir, series },
                };
            }
            Command::Sessions {
                kind,
                person,
                tag,
                search,
            } => cli::Request::Sessions {
                kind,
                person,
                // A tag given blank matches no session.
                tag: tag.map(|tag| domain::session::tag_name(&tag).unwrap_or_default()),
                search,
            },
            Command::Show { id } => cli::Request::Show { id },
            Command::Delete { id } => cli::Request::Delete { id },
            Command::Rename { id, title, kind } => cli::Request::Rename { id, title, kind },
            Command::Ask { id, question } => cli::Request::Ask {
                id,
                question: question.join(" "),
            },
            Command::Action { id, name } => cli::Request::Action { id, name },
            Command::Send { id, answer } => cli::Request::Send { id, answer },
            Command::Translate { id, lang, off: _ } => cli::Request::Translate {
                id,
                language: lang.unwrap_or_default().trim().to_lowercase(),
            },
            Command::Note { id, text } => cli::Request::Note {
                id,
                text: text.join(" "),
            },
            Command::Export { id, format } => cli::Request::Export { id, format },
            Command::Speaker {
                id,
                label,
                name,
                person,
                clear: _,
            } => {
                let who = match (name, person) {
                    (Some(name), _) => cli::Who::Name(name),
                    (_, Some(person)) => cli::Who::Person(person),
                    _ => cli::Who::Nobody,
                };
                cli::Request::Speaker { id, label, who }
            }
            Command::Assign { id, target } => match target {
                AssignTarget::Line {
                    who,
                    at,
                    person,
                    name,
                } => cli::Request::AssignLine {
                    id,
                    who,
                    at,
                    person,
                    name,
                },
                AssignTarget::All { person, name } => cli::Request::AssignAll { id, person, name },
            },
            Command::Context { id, add, remove } => cli::Request::Context { id, add, remove },
            Command::Participant {
                id,
                name,
                person,
                remove,
            } => cli::Request::Participant {
                id,
                remove: remove.is_some(),
                person: remove.or(person),
                name,
            },
            Command::Line {
                id,
                who,
                at,
                remove: _,
                text,
                merge,
                split,
            } => cli::Request::Line {
                id,
                who,
                at,
                change: match (text, merge, split) {
                    (Some(text), _, _) => cli::LineChange::Edit(text),
                    (_, Some((other, other_at)), _) => cli::LineChange::Merge(other, other_at),
                    (_, _, Some(offset)) => cli::LineChange::Split(offset),
                    (None, None, None) => cli::LineChange::Remove,
                },
            },
            Command::People { action } => cli::Request::People(match action {
                None => cli::People::List,
                Some(PeopleCommand::Adopt) => cli::People::Adopt,
                Some(PeopleCommand::Add { name }) => cli::People::Add { name },
                Some(PeopleCommand::Rename { id, name }) => cli::People::Rename { id, name },
                Some(PeopleCommand::Merge { into, from }) => cli::People::Merge { into, from },
                Some(PeopleCommand::Forget { id }) => cli::People::Forget { id },
            }),
            Command::Tag { action } => cli::Request::Tag(match action {
                TagCommand::List => cli::Tag::List,
                TagCommand::Add { id, tag } => cli::Tag::Add { id, tag },
                TagCommand::Remove { id, tag } => cli::Tag::Remove { id, tag },
                TagCommand::Rename { from, to } => cli::Tag::Rename { from, to },
                TagCommand::Delete { tag } => cli::Tag::Delete { tag },
            }),
            Command::Window { action } => {
                let call = |call| cli::Window::Call { call, path: None };
                cli::Request::Window(match action {
                    WindowCommand::Focus => call("focus"),
                    WindowCommand::Config => call("config"),
                    WindowCommand::New => call("new_session"),
                    WindowCommand::Sessions => call("sessions"),
                    WindowCommand::Import { path } => cli::Window::Call {
                        call: "import",
                        path,
                    },
                    WindowCommand::Action { name } => cli::Window::Action { name },
                    WindowCommand::Toggle => cli::Window::Toggle,
                })
            }
            Command::Import {
                path,
                title,
                kind,
                language,
                participant,
                date,
                no_wait,
            } => cli::Request::Import {
                path,
                title,
                kind,
                language,
                participant,
                started_at: date,
                wait: !no_wait,
            },
        };
        Run::Client(request)
    }
}

/// The `eco-launch` program: open the window as `eco start` does, a failure
/// shown as a notification.
pub async fn open_window() -> std::process::ExitCode {
    // The notifier is dropped before the exit, which waits for what it shows.
    let notifier = session::notifier();
    match lifecycle::open_window(&PlatformService, &Address::user(), notifier.as_ref()).await {
        true => std::process::ExitCode::SUCCESS,
        false => std::process::ExitCode::FAILURE,
    }
}

/// The `eco` program: run the command line.
pub async fn run() -> Result<()> {
    let ran = match Run::from(Cli::parse().command) {
        Run::SetUp { harnesses } => set_up(harnesses).await,
        Run::Start { show_window } => {
            lifecycle::start(&PlatformService, &Address::user(), show_window).await
        }
        Run::Stop => lifecycle::stop(&Address::user()).await,
        Run::Restart => lifecycle::restart(&PlatformService, &Address::user()).await,
        Run::Update { version, check } => {
            exit_with(cli::print(installer::run(version, check).await))
        }
        Run::Uninstall { everything } => {
            exit_with(cli::print(installer::run_uninstall(everything).await))
        }
        Run::Version => exit_with(cli::print(installer::run_version().await)),
        Run::Doctor => exit_with(doctor::run(&Address::user()).await),
        Run::Status {
            expect_current_exe,
            window_open,
        } => exit_with(lifecycle::status(&Address::user(), expect_current_exe, window_open).await?),
        Run::Daemon {
            replay,
            headless,
            save_sessions,
        } => {
            installer::tidy();
            session::run(&paths::config_file(), replay, headless, save_sessions).await
        }
        #[cfg(windows)]
        Run::Detach => adapters::service_windows::detach(),
        #[cfg(windows)]
        Run::ApplyUpdate { package, sha256 } => {
            adapters::installer_windows::apply(&package, sha256).await;
            Ok(())
        }
        Run::ApplyUninstall { everything } => {
            // The steps are dropped before the exit, which waits for the toast.
            let removed = {
                let steps = apply::Local::new(installer::installer(), session::removal_notifier());
                apply::uninstall(&steps, everything).await
            };
            exit_with(i32::from(!removed))
        }
        Run::Diarize { model } => adapters::diarizer_process::serve(&model),
        Run::Usage => {
            print!("{}", usage_spec());
            Ok(())
        }
        Run::Key(command) => key(command).map(|done| println!("eco: {done}")),
        Run::BenchLlm => bench::llm::run().await,
        Run::BenchDiarization(options) => bench::diarization::run(options).await,
        Run::BenchPeople { dir, series } => bench::people::run(dir, series).await,
        // The client prints its JSON; its code is the exit status.
        Run::Client(request) => {
            exit_with(lifecycle::ask(&PlatformService, &Address::user(), request).await?)
        }
    };
    // A bad config is the user's to fix: say what is wrong, without a trace.
    if let Err(failure) = &ran
        && let Some(error) = failure.downcast_ref::<config::ConfigError>()
    {
        eprintln!("eco: {error}");
        std::process::exit(1);
    }
    ran
}

/// End with exit status `code`: return for 0, so what is owned is dropped.
fn exit_with(code: i32) -> Result<()> {
    match code {
        0 => Ok(()),
        code => std::process::exit(code),
    }
}

/// `eco key`: store or remove a key in the Windows Credential Manager; what
/// was done. A failure is the user's to fix, said as a bad config is.
fn key(command: KeyChange) -> Result<String> {
    let done = match command {
        KeyChange::Set { name } => credentials::set(&name),
        KeyChange::Remove { name } => credentials::remove(&name),
    };
    Ok(done.map_err(|failure| config::ConfigError(failure.to_string()))?)
}

/// A line named `WHO@AT`: who said it and when.
fn line_named(value: &str) -> std::result::Result<(String, f64), String> {
    let (who, at) = value
        .rsplit_once('@')
        .ok_or_else(|| format!("{value:?} is not WHO@AT"))?;
    let at = at.parse::<f64>().map_err(|e| format!("{at:?}: {e}"))?;
    Ok((who.into(), at))
}

/// A SHA-256 written as its 64 hex digits.
#[cfg(windows)]
fn sha256(value: &str) -> std::result::Result<[u8; 32], String> {
    installer::checksum(value).ok_or_else(|| format!("{value:?} is not 64 hex digits"))
}

/// What `eco window <words>` asks, as a global shortcut's command runs it.
fn window_request(words: &str) -> Option<cli::Window> {
    let args = ["eco", "window"]
        .into_iter()
        .chain(words.split_whitespace());
    match Run::from(Cli::try_parse_from(args).ok()?.command) {
        Run::Client(cli::Request::Window(window)) => Some(window),
        _ => None,
    }
}

/// Download the models, load eco's rules into the desktop, then publish the
/// skill to `harnesses` and refresh it wherever it is already installed. A
/// desktop config it cannot write is a warning and exit status 1 after the
/// rest ran.
async fn set_up(harnesses: Vec<String>) -> Result<()> {
    // The on-device cleanup and transcription models are downloaded only when
    // the config asks for them.
    let config = config::load(&paths::config_file()).ok();
    let cleanup = config
        .as_ref()
        .is_some_and(|config| config.stt.cleanup.mode == config::CleanupMode::Local);
    let local_stt = config
        .as_ref()
        .is_some_and(crate::adapters::stt_local::configured);
    for done in setup::run(cleanup, local_stt).await? {
        println!("eco: {done}");
    }
    let mut tied = true;
    for desktop in setup::desktop() {
        match desktop.integrate() {
            Ok(done) => done.iter().for_each(|done| println!("eco: {done}")),
            Err(warning) => {
                eprintln!("eco: warning: {warning}");
                tied = false;
            }
        }
    }
    let home = paths::home();
    for harness in skill_targets(&home, harnesses) {
        println!("eco: {}", skill::install(&home, &harness)?);
    }
    // The rest of setup ran; the exit status still says eco is not tied in.
    if !tied {
        std::process::exit(1);
    }
    Ok(())
}

/// The harnesses to publish the skill to: `asked`, then each harness under
/// `home` that already holds eco's skill and was not asked.
fn skill_targets(home: &Path, asked: Vec<String>) -> Vec<String> {
    let mut targets = asked;
    for harness in skill::installed(home) {
        if !targets.iter().any(|target| target == harness) {
            targets.push(harness.into());
        }
    }
    targets
}

/// The usage spec of the visible `eco` command line, generated from its clap
/// definition. It leaves out the version, which release-please moves, so that
/// docs/cli.md only changes with the commands.
fn usage_spec() -> String {
    let mut spec = clap_usage::spec(&mut <Cli as clap::CommandFactory>::command(), "eco");
    spec.version = None;
    spec.cmd.subcommands.retain(|_, command| !command.hide);
    spec.to_string()
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("eco").chain(args.iter().copied()))
    }

    fn run(args: &[&str]) -> Run {
        Run::from(parse(args).expect("parses").command)
    }

    fn request(args: &[&str]) -> cli::Request {
        let Run::Client(request) = run(args) else {
            panic!("expected a request to the daemon")
        };
        request
    }

    fn rejected(args: &[&str]) -> ErrorKind {
        parse(args).expect_err("rejected").kind()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn the_cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn the_usage_spec_names_every_visible_top_level_command() {
        let spec = usage_spec();
        for command in Cli::command().get_subcommands() {
            let line = format!("\ncmd {} ", command.get_name());
            assert_eq!(
                spec.contains(&line),
                !command.is_hide_set(),
                "{line:?} in the spec"
            );
        }
    }

    #[test]
    fn a_command_is_required_and_must_exist() {
        assert_eq!(
            rejected(&[]),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
        assert_eq!(rejected(&["record"]), ErrorKind::InvalidSubcommand);
        assert_eq!(rejected(&["--version"]), ErrorKind::DisplayVersion);
    }

    #[test]
    fn setup_takes_harnesses_split_on_commas() {
        let Run::SetUp { harnesses } = run(&["setup"]) else {
            panic!("expected setup")
        };
        assert!(harnesses.is_empty());
        let Run::SetUp { harnesses } = run(&["setup", "--harnesses", "agents,claude-code"]) else {
            panic!("expected setup")
        };
        assert_eq!(harnesses, strings(&["agents", "claude-code"]));
    }

    #[test]
    fn setup_publishes_the_skill_where_it_is_installed_once() {
        let home = tempfile::tempdir().unwrap();
        assert!(skill_targets(home.path(), Vec::new()).is_empty());
        skill::install(home.path(), "claude-code").unwrap();
        assert_eq!(
            skill_targets(home.path(), strings(&["agents"])),
            strings(&["agents", "claude-code"])
        );
        assert_eq!(
            skill_targets(home.path(), strings(&["claude-code"])),
            strings(&["claude-code"])
        );
    }

    #[test]
    fn start_opens_the_window_unless_headless() {
        assert!(matches!(run(&["start"]), Run::Start { show_window: true }));
        assert!(matches!(
            run(&["start", "--headless"]),
            Run::Start { show_window: false }
        ));
    }

    #[test]
    fn key_sets_and_removes_one_named_key() {
        assert!(matches!(
            run(&["key", "set", "deepgram"]),
            Run::Key(KeyChange::Set { name }) if name == "deepgram"
        ));
        assert!(matches!(
            run(&["key", "remove", "groq"]),
            Run::Key(KeyChange::Remove { name }) if name == "groq"
        ));
        assert_eq!(
            rejected(&["key", "set"]),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            rejected(&["key", "set", "a", "b"]),
            ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn key_list_asks_the_daemon_for_the_key_names() {
        assert!(matches!(request(&["key", "list"]), cli::Request::Keys));
        assert_eq!(
            rejected(&["key", "list", "deepgram"]),
            ErrorKind::UnknownArgument
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_linux_key_says_to_keep_keys_in_omapass_as_a_config_error_does() {
        for command in [
            KeyChange::Set { name: "dg".into() },
            KeyChange::Remove { name: "dg".into() },
        ] {
            let failure = key(command).unwrap_err();
            let said = failure.downcast_ref::<config::ConfigError>().unwrap();
            assert_eq!(
                said.0,
                credentials::CredentialError::Unavailable.to_string()
            );
        }
    }

    #[test]
    fn stop_and_restart_take_no_arguments() {
        assert!(matches!(run(&["stop"]), Run::Stop));
        assert!(matches!(run(&["restart"]), Run::Restart));
        assert_eq!(rejected(&["stop", "now"]), ErrorKind::UnknownArgument);
    }

    #[test]
    fn update_installs_the_latest_or_a_version_or_only_checks() {
        assert!(matches!(
            run(&["update"]),
            Run::Update {
                version: None,
                check: false
            }
        ));
        assert!(matches!(
            run(&["update", "--version", "0.3.0"]),
            Run::Update { version: Some(version), check: false } if version == "0.3.0"
        ));
        assert!(matches!(
            run(&["update", "--check"]),
            Run::Update {
                version: None,
                check: true
            }
        ));
        assert_eq!(
            rejected(&["update", "--check", "--version", "0.3.0"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn a_command_that_succeeds_returns_to_drop_what_it_owns() {
        assert!(exit_with(0).is_ok());
    }

    #[test]
    fn version_and_doctor_take_no_arguments() {
        assert!(matches!(run(&["version"]), Run::Version));
        assert!(matches!(run(&["doctor"]), Run::Doctor));
        assert_eq!(rejected(&["doctor", "now"]), ErrorKind::UnknownArgument);
    }

    #[test]
    fn status_checks_only_what_its_hidden_flags_ask() {
        assert!(matches!(
            run(&["status"]),
            Run::Status {
                expect_current_exe: false,
                window_open: false
            }
        ));
        assert!(matches!(
            run(&["status", "--expect-current-exe", "--window-open"]),
            Run::Status {
                expect_current_exe: true,
                window_open: true
            }
        ));
    }

    #[test]
    fn the_daemon_captures_shows_and_saves_by_default() {
        let Run::Daemon {
            replay,
            headless,
            save_sessions,
        } = run(&["daemon"])
        else {
            panic!("expected daemon")
        };
        assert_eq!((replay, headless, save_sessions), (None, false, true));
    }

    #[test]
    fn foreground_daemon_takes_replay_flags() {
        let Run::Daemon {
            replay,
            headless,
            save_sessions,
        } = run(&["daemon", "--replay", "a.wav", "--headless", "--no-save"])
        else {
            panic!("expected daemon")
        };
        assert_eq!(
            (replay, headless, save_sessions),
            (Some(PathBuf::from("a.wav")), true, false)
        );
    }

    #[test]
    fn diarize_needs_its_model() {
        assert!(matches!(
            run(&["diarize", "embed.onnx"]),
            Run::Diarize { model } if model == Path::new("embed.onnx")
        ));
        assert_eq!(rejected(&["diarize"]), ErrorKind::MissingRequiredArgument);
    }

    #[cfg(windows)]
    #[test]
    fn detach_starts_the_daemon_in_the_background() {
        assert!(matches!(run(&["detach"]), Run::Detach));
    }

    #[cfg(windows)]
    #[test]
    fn apply_update_takes_the_package_and_its_checksum() {
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(matches!(
            run(&["apply-update", r"C:\Temp\eco.msi", digest]),
            Run::ApplyUpdate { package, sha256 }
                if package == Path::new(r"C:\Temp\eco.msi")
                    && Some(sha256) == crate::installer::checksum(digest)
        ));
        assert_eq!(
            rejected(&["apply-update", r"C:\Temp\eco.msi"]),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            rejected(&["apply-update", r"C:\Temp\eco.msi", "abc"]),
            ErrorKind::ValueValidation
        );
    }

    #[test]
    fn uninstall_keeps_the_data_unless_everything_is_named() {
        assert!(matches!(
            run(&["uninstall"]),
            Run::Uninstall { everything: false }
        ));
        assert!(matches!(
            run(&["uninstall", "--everything"]),
            Run::Uninstall { everything: true }
        ));
        assert!(matches!(
            run(&["apply-uninstall", "--everything"]),
            Run::ApplyUninstall { everything: true }
        ));
        assert_eq!(rejected(&["uninstall", "now"]), ErrorKind::UnknownArgument);
    }

    #[test]
    fn usage_prints_the_spec() {
        assert!(matches!(run(&["usage"]), Run::Usage));
    }

    #[test]
    fn bench_needs_a_target() {
        assert!(matches!(run(&["bench", "llm"]), Run::BenchLlm));
        assert_eq!(
            rejected(&["bench"]),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn bench_diarization_defaults() {
        let Run::BenchDiarization(options) = run(&["bench", "diarization", "ami"]) else {
            panic!("expected bench diarization")
        };
        assert_eq!(options.dir, PathBuf::from("ami"));
        assert_eq!(
            (options.list, options.model, options.output),
            (None, None, None)
        );
        assert_eq!(options.dump, None);
        assert_eq!(options.thresholds, [0.7]);
        assert_eq!(
            (options.merges, options.min_shares, options.settles),
            (vec![0.3], vec![0.02], vec![120])
        );
        assert_eq!(
            (options.reclusters, options.everys, options.stack),
            (vec![0.5], vec![400], None)
        );
        assert_eq!(options.collar, 0.0);
    }

    #[test]
    fn bench_diarization_takes_its_options_and_thresholds_split_on_commas() {
        let Run::BenchDiarization(options) = run(&[
            "bench",
            "diarization",
            "ami",
            "--list",
            "dev.txt",
            "--model",
            "embed.onnx",
            "--threshold",
            "0.5,0.7",
            "--merge",
            "0.3,0.4",
            "--min-share",
            "0.1",
            "--settle",
            "60,120",
            "--recluster",
            "0.6,0.7",
            "--every",
            "200,400",
            "--stack",
            "3",
            "--collar",
            "0.25",
            "--output",
            "out",
            "--dump",
            "emb",
        ]) else {
            panic!("expected bench diarization")
        };
        assert_eq!(options.list, Some(PathBuf::from("dev.txt")));
        assert_eq!(options.model, Some(PathBuf::from("embed.onnx")));
        assert_eq!(options.output, Some(PathBuf::from("out")));
        assert_eq!(options.thresholds, [0.5, 0.7]);
        assert_eq!(options.dump, Some(PathBuf::from("emb")));
        assert_eq!(
            (options.merges, options.min_shares, options.settles),
            (vec![0.3, 0.4], vec![0.1], vec![60, 120])
        );
        assert_eq!(
            (options.reclusters, options.everys, options.stack),
            (vec![0.6, 0.7], vec![200, 400], Some(3.0))
        );
        assert_eq!(options.collar, 0.25);
        assert_eq!(
            rejected(&["bench", "diarization", "ami", "--threshold", "high"]),
            ErrorKind::ValueValidation
        );
    }

    #[test]
    fn bench_people_runs_four_series_by_default() {
        let Run::BenchPeople { dir, series } = run(&["bench", "people", "ami"]) else {
            panic!("expected bench people")
        };
        assert_eq!(dir, PathBuf::from("ami"));
        assert_eq!(series, strings(&["ES2004", "IS1009", "TS3003", "EN2002"]));
        let Run::BenchPeople { series, .. } =
            run(&["bench", "people", "ami", "--series", "ES2004,TS3003"])
        else {
            panic!("expected bench people")
        };
        assert_eq!(series, strings(&["ES2004", "TS3003"]));
    }

    #[test]
    fn sessions_filter_nothing_by_default() {
        assert!(matches!(
            request(&["sessions"]),
            cli::Request::Sessions {
                kind: None,
                person: None,
                tag: None,
                search: None
            }
        ));
    }

    #[test]
    fn sessions_take_filters_and_a_tag_with_its_spaces_collapsed() {
        let cli::Request::Sessions {
            kind,
            person,
            tag,
            search,
        } = request(&[
            "sessions",
            "--kind",
            "meeting",
            "--person",
            "p1",
            "--tag",
            " Big   Deal ",
            "--search",
            "budget",
        ])
        else {
            panic!("expected sessions")
        };
        assert_eq!(
            (kind, person, tag, search),
            (
                Some("meeting".into()),
                Some("p1".into()),
                Some("Big Deal".into()),
                Some("budget".into())
            )
        );
    }

    #[test]
    fn a_blank_tag_matches_no_session() {
        assert!(matches!(
            request(&["sessions", "--tag", "  "]),
            cli::Request::Sessions { tag: Some(tag), .. } if tag.is_empty()
        ));
    }

    #[test]
    fn show_delete_and_export_name_one_session() {
        assert!(matches!(request(&["show", "n1"]), cli::Request::Show { id } if id == "n1"));
        assert!(matches!(request(&["delete", "n1"]), cli::Request::Delete { id } if id == "n1"));
        assert!(matches!(
            request(&["export", "n1"]),
            cli::Request::Export { id, format } if id == "n1" && format == "vtt"
        ));
        assert!(matches!(
            request(&["export", "n1", "--format", "md"]),
            cli::Request::Export { id, format } if id == "n1" && format == "md"
        ));
        assert_eq!(
            rejected(&["export", "n1", "--format", "srt"]),
            ErrorKind::InvalidValue
        );
        assert_eq!(rejected(&["show"]), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn rename_changes_only_what_it_is_given() {
        assert!(matches!(
            request(&["rename", "n1", "--title", "Standup"]),
            cli::Request::Rename { id, title: Some(title), kind: None }
                if id == "n1" && title == "Standup"
        ));
        assert!(matches!(
            request(&["rename", "n1", "--kind", "idea"]),
            cli::Request::Rename { title: None, kind: Some(kind), .. } if kind == "idea"
        ));
    }

    #[test]
    fn ask_takes_the_rest_of_the_line_as_the_question() {
        assert!(matches!(
            request(&["ask", "n1", "o", "que", "decidimos?"]),
            cli::Request::Ask { id, question } if id == "n1" && question == "o que decidimos?"
        ));
        assert_eq!(rejected(&["ask", "n1"]), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn note_takes_the_rest_of_the_line_as_the_text() {
        assert!(matches!(
            request(&["note", "n1", "budget", "is", "10k"]),
            cli::Request::Note { id, text } if id == "n1" && text == "budget is 10k"
        ));
        assert_eq!(
            rejected(&["note", "n1"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn action_and_send_name_the_session_and_what_to_run() {
        assert!(matches!(
            request(&["action", "n1", "summary"]),
            cli::Request::Action { id, name } if id == "n1" && name == "summary"
        ));
        assert!(matches!(
            request(&["send", "n1", "a3"]),
            cli::Request::Send { id, answer } if id == "n1" && answer == "a3"
        ));
        assert_eq!(
            rejected(&["send", "n1"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn translate_lowercases_the_language_and_off_stops() {
        assert!(matches!(
            request(&["translate", "n1", "--lang", " PT "]),
            cli::Request::Translate { id, language } if id == "n1" && language == "pt"
        ));
        assert!(matches!(
            request(&["translate", "n1", "--off"]),
            cli::Request::Translate { language, .. } if language.is_empty()
        ));
        assert_eq!(
            rejected(&["translate", "n1"]),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            rejected(&["translate", "n1", "--lang", "pt", "--off"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn speaker_is_a_name_a_person_or_nobody() {
        assert!(matches!(
            request(&["speaker", "n1", "S1", "--name", "Ana"]),
            cli::Request::Speaker { id, label, who: cli::Who::Name(name) }
                if id == "n1" && label == "S1" && name == "Ana"
        ));
        assert!(matches!(
            request(&["speaker", "n1", "S1", "--person", "p1"]),
            cli::Request::Speaker { who: cli::Who::Person(person), .. } if person == "p1"
        ));
        assert!(matches!(
            request(&["speaker", "n1", "S1", "--clear"]),
            cli::Request::Speaker {
                who: cli::Who::Nobody,
                ..
            }
        ));
        assert_eq!(
            rejected(&["speaker", "n1", "S1"]),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            rejected(&["speaker", "n1", "S1", "--name", "Ana", "--clear"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn assign_line_names_the_line_by_speaker_and_time() {
        assert!(matches!(
            request(&["assign", "n1", "line", "S1", "12.5", "--person", "p1"]),
            cli::Request::AssignLine { id, who, at, person: Some(person), name: None }
                if id == "n1" && who == "S1" && at == 12.5 && person == "p1"
        ));
        assert_eq!(
            rejected(&["assign", "n1", "line", "S1", "soon", "--person", "p1"]),
            ErrorKind::ValueValidation
        );
        assert_eq!(
            rejected(&["assign", "n1", "line", "S1", "12.5"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn assign_all_takes_one_person() {
        assert!(matches!(
            request(&["assign", "n1", "all", "--name", "Ana"]),
            cli::Request::AssignAll { id, person: None, name: Some(name) }
                if id == "n1" && name == "Ana"
        ));
        assert_eq!(
            rejected(&["assign", "n1", "all", "--name", "Ana", "--person", "p1"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn participant_links_by_name_or_person_and_removes_by_person() {
        assert!(matches!(
            request(&["participant", "n1", "--name", "Ana"]),
            cli::Request::Participant { id, person: None, name: Some(name), remove: false }
                if id == "n1" && name == "Ana"
        ));
        assert!(matches!(
            request(&["participant", "n1", "--person", "p1"]),
            cli::Request::Participant { person: Some(person), name: None, remove: false, .. }
                if person == "p1"
        ));
        assert!(matches!(
            request(&["participant", "n1", "--remove", "p1"]),
            cli::Request::Participant { person: Some(person), name: None, remove: true, .. }
                if person == "p1"
        ));
        assert_eq!(
            rejected(&["participant", "n1"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn context_flags_repeat() {
        assert!(matches!(
            request(&["context", "n1"]),
            cli::Request::Context { id, add, remove } if id == "n1" && add.is_empty() && remove.is_empty()
        ));
        let cli::Request::Context { add, remove, .. } = request(&[
            "context", "n1", "--add", "resume", "--add", "notes", "--remove", "web",
        ]) else {
            panic!("expected context")
        };
        assert_eq!(
            (add, remove),
            (strings(&["resume", "notes"]), strings(&["web"]))
        );
    }

    #[test]
    fn line_is_removed_or_given_new_text() {
        assert!(matches!(
            request(&["line", "n1", "me", "3.5", "--remove"]),
            cli::Request::Line { id, who, at, change: cli::LineChange::Remove }
                if id == "n1" && who == "me" && at == 3.5
        ));
        assert!(matches!(
            request(&["line", "n1", "me", "3.5", "--text", "fixed"]),
            cli::Request::Line { change: cli::LineChange::Edit(text), .. } if text == "fixed"
        ));
        assert_eq!(
            rejected(&["line", "n1", "me", "3.5"]),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            rejected(&["line", "n1", "me", "3.5", "--remove", "--text", "fixed"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn line_is_merged_with_another_or_split_at_a_character() {
        assert!(matches!(
            request(&["line", "n1", "me", "3.5", "--merge", "Speaker 1@7.25"]),
            cli::Request::Line { change: cli::LineChange::Merge(who, at), .. }
                if who == "Speaker 1" && at == 7.25
        ));
        assert!(matches!(
            request(&["line", "n1", "me", "3.5", "--split", "12"]),
            cli::Request::Line {
                change: cli::LineChange::Split(12),
                ..
            }
        ));
        for wrong in ["Speaker 1", "Speaker 1@soon"] {
            assert_eq!(
                rejected(&["line", "n1", "me", "3.5", "--merge", wrong]),
                ErrorKind::ValueValidation,
                "{wrong}"
            );
        }
        assert_eq!(
            rejected(&["line", "n1", "me", "3.5", "--split=-1"]),
            ErrorKind::ValueValidation
        );
        assert_eq!(
            rejected(&["line", "n1", "me", "3.5", "--split", "2", "--merge", "me@4"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn tag_needs_an_action() {
        assert!(matches!(
            request(&["tag", "list"]),
            cli::Request::Tag(cli::Tag::List)
        ));
        assert!(matches!(
            request(&["tag", "add", "n1", "work"]),
            cli::Request::Tag(cli::Tag::Add { id, tag }) if id == "n1" && tag == "work"
        ));
        assert!(matches!(
            request(&["tag", "remove", "n1", "work"]),
            cli::Request::Tag(cli::Tag::Remove { id, tag }) if id == "n1" && tag == "work"
        ));
        assert!(matches!(
            request(&["tag", "rename", "work", "job"]),
            cli::Request::Tag(cli::Tag::Rename { from, to }) if from == "work" && to == "job"
        ));
        assert!(matches!(
            request(&["tag", "delete", "work"]),
            cli::Request::Tag(cli::Tag::Delete { tag }) if tag == "work"
        ));
        assert_eq!(
            rejected(&["tag"]),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn people_without_an_action_lists_them() {
        assert!(matches!(
            request(&["people"]),
            cli::Request::People(cli::People::List)
        ));
        assert!(matches!(
            request(&["people", "adopt"]),
            cli::Request::People(cli::People::Adopt)
        ));
        assert!(matches!(
            request(&["people", "add", "Ana"]),
            cli::Request::People(cli::People::Add { name }) if name == "Ana"
        ));
        assert!(matches!(
            request(&["people", "rename", "p1", "Ana"]),
            cli::Request::People(cli::People::Rename { id, name }) if id == "p1" && name == "Ana"
        ));
        assert!(matches!(
            request(&["people", "merge", "p1", "p2"]),
            cli::Request::People(cli::People::Merge { into, from }) if into == "p1" && from == "p2"
        ));
        assert!(matches!(
            request(&["people", "forget", "p1"]),
            cli::Request::People(cli::People::Forget { id }) if id == "p1"
        ));
    }

    #[test]
    fn window_commands_name_their_window_call() {
        for (command, name) in [
            ("focus", "focus"),
            ("config", "config"),
            ("new", "new_session"),
            ("sessions", "sessions"),
            ("import", "import"),
        ] {
            assert!(
                matches!(
                    request(&["window", command]),
                    cli::Request::Window(cli::Window::Call { call, path: None }) if call == name
                ),
                "eco window {command}"
            );
        }
        assert!(matches!(
            request(&["window", "import", "talk.mp4"]),
            cli::Request::Window(cli::Window::Call { call: "import", path: Some(path) })
                if path == Path::new("talk.mp4")
        ));
        assert!(matches!(
            request(&["window", "action", "summary"]),
            cli::Request::Window(cli::Window::Action { name }) if name == "summary"
        ));
        assert!(matches!(
            request(&["window", "toggle"]),
            cli::Request::Window(cli::Window::Toggle)
        ));
    }

    #[test]
    fn import_waits_and_guesses_everything_by_default() {
        assert!(matches!(
            request(&["import", "talk.mp4"]),
            cli::Request::Import {
                path,
                title: None,
                kind: None,
                language: None,
                participant: None,
                started_at: None,
                wait: true,
            } if path == Path::new("talk.mp4")
        ));
    }

    #[test]
    fn import_takes_its_options_and_a_local_date() {
        let cli::Request::Import {
            title,
            kind,
            language,
            participant,
            started_at,
            wait,
            ..
        } = request(&[
            "import",
            "talk.mp4",
            "--title",
            "Talk",
            "--kind",
            "meeting",
            "--language",
            "pt",
            "--participant",
            "p1",
            "--date",
            "2026-09-30 14:30",
            "--no-wait",
        ])
        else {
            panic!("expected import")
        };
        assert_eq!(
            (title, kind, language, participant),
            (
                Some("Talk".into()),
                Some("meeting".into()),
                Some("pt".into()),
                Some("p1".into())
            )
        );
        assert_eq!(started_at, cli::local_date("2026-09-30T14:30").ok());
        assert!(!wait);
        assert_eq!(
            rejected(&["import", "talk.mp4", "--date", "30/09/2026"]),
            ErrorKind::ValueValidation
        );
    }
}
