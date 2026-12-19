//! A session as Markdown: what it is, then its lines, notes and kept answers
//! as they read now.

use chrono::DateTime;

use crate::domain::session::{Entry, Session, Suggestion};

/// `session` as a Markdown document, naming each person `id` with
/// `person_name` where the session knows them only by id: attendees, and
/// speakers linked without a name of their own.
pub fn session(session: &Session, person_name: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let title = one_line(&session.title);
    let title = if title.is_empty() {
        "Untitled session".to_string()
    } else {
        title
    };
    out.push_str(&format!("# {title}\n\n"));
    if !session.kind.is_empty() {
        out.push_str(&format!("- **Kind:** {}\n", one_line(&session.kind)));
    }
    out.push_str(&format!("- **Started:** {}\n", date(session.started_at)));
    if !session.language.is_empty() {
        out.push_str(&format!("- **Language:** {}\n", session.language));
    }
    if !session.tags().is_empty() {
        out.push_str(&format!("- **Tags:** {}\n", session.tags().join(", ")));
    }
    let attendees: Vec<String> = session
        .attendee_ids()
        .into_iter()
        .map(|id| one_line(&person_name(&id).unwrap_or(id)))
        .collect();
    if !attendees.is_empty() {
        out.push_str(&format!("- **Attendees:** {}\n", attendees.join(", ")));
    }

    let (mut lines, mut notes, mut answers) = (Vec::new(), Vec::new(), Vec::new());
    for entry in &session.timeline {
        match entry {
            Entry::Speech(speech) => lines.push(speech),
            Entry::Note(note) => notes.push(note),
            Entry::Suggestion(answer) if answer.done => answers.push(answer),
            Entry::Suggestion(_) => {}
        }
    }
    let mut speakers: Vec<String> = Vec::new();
    for speech in &lines {
        let name = named(session, &speech.who, &person_name);
        if !speakers.contains(&name) {
            speakers.push(name);
        }
    }
    if !speakers.is_empty() {
        out.push_str(&format!("- **Speakers:** {}\n", speakers.join(", ")));
    }

    if !lines.is_empty() {
        out.push_str("\n## Transcript\n\n");
        for speech in lines {
            let head = format!(
                "[{}] {}: ",
                stamp(speech.at - session.started_at),
                named(session, &speech.who, &person_name)
            );
            bullet(&mut out, &head, &speech.text);
        }
    }
    if !notes.is_empty() {
        out.push_str("\n## Notes\n\n");
        for note in notes {
            bullet(
                &mut out,
                &format!("[{}] ", stamp(note.at - session.started_at)),
                &note.text,
            );
        }
    }
    if !answers.is_empty() {
        out.push_str("\n## Answers\n");
        for answer in answers {
            out.push_str(&format!(
                "\n### [{}] {}\n\n{}\n",
                stamp(answer.at - session.started_at),
                label(answer),
                answer.text.trim()
            ));
        }
    }
    format!("{}\n", out.trim_end())
}

/// The name a line's speaker goes by: the one given in the session, or the
/// person they are by id, or their label.
fn named(session: &Session, label: &str, person_name: &impl Fn(&str) -> Option<String>) -> String {
    let name = session.name_of(label);
    if name != label {
        return one_line(name);
    }
    session
        .person_of(label)
        .and_then(person_name)
        .map_or_else(|| label.to_string(), |name| one_line(&name))
}

/// What an answer is headed with: its action and, when that is another thing,
/// the prompt it was asked with.
fn label(answer: &Suggestion) -> String {
    let action = one_line(&answer.action);
    let prompt = one_line(&answer.prompt);
    if prompt == action {
        return action;
    }
    [action, prompt]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A list item whose later lines are indented under it.
fn bullet(out: &mut String, head: &str, text: &str) {
    let mut lines = text.lines();
    out.push_str(&format!("- {head}{}\n", lines.next().unwrap_or_default()));
    for line in lines {
        out.push_str(&format!("  {line}\n"));
    }
}

/// When a session began, to the minute, in UTC: `started_at` is seconds since
/// the epoch, and the domain reads no time zone.
fn date(seconds: f64) -> String {
    DateTime::from_timestamp(seconds.floor() as i64, 0)
        .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

/// How long after the start something was said, as `mm:ss` or `h:mm:ss`.
fn stamp(seconds: f64) -> String {
    let whole = seconds.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (whole / 3600, whole % 3600 / 60, whole % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Text on one line: runs of whitespace become one space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::domain::session::{LIVE, Note, Session};
    use crate::ports::Record;

    fn began(title: &str, kind: &str, language: &str, started: f64) -> Session {
        Session::begin_at(title, kind, LIVE, language, started, Box::new(|_| {}))
    }

    fn record(value: Value) -> Record {
        value.as_object().expect("a record is an object").clone()
    }

    fn answer(id: &str, action: &str, prompt: &str, text: &str, at: f64, done: bool) -> Suggestion {
        Suggestion {
            id: id.into(),
            action: action.into(),
            model: "m".into(),
            at,
            prompt: prompt.into(),
            request: "request".into(),
            text: text.into(),
            draft: String::new(),
            done,
        }
    }

    #[test]
    fn a_session_reads_as_markdown() {
        let started = 1_700_000_000.0;
        let mut session = began("Retro & planning", "meeting", "pt-BR", started);
        session.tag("Acme");
        session.hear_at("Speaker 1", "Bom dia.", started + 1.0);
        session.hear_at("Speaker 2", "Tudo bem?", started + 65.0);
        session.rename_speaker("Speaker 1", "Ana");
        session.set_attendee("p1", true);
        session.timeline.push(Entry::Note(Note {
            id: "n1".into(),
            text: "Lembrete.".into(),
            at: started + 120.0,
        }));
        session.timeline.push(Entry::Suggestion(answer(
            "a1",
            "summary",
            "Resuma",
            "**Decisões**",
            started + 180.0,
            true,
        )));
        session.timeline.push(Entry::Suggestion(answer(
            "a2",
            "ask",
            "E o prazo?",
            "Sexta.",
            started + 240.0,
            true,
        )));
        assert!(session.remove("a2").is_some());
        session.timeline.push(Entry::Suggestion(answer(
            "a3",
            "ask",
            "Ainda?",
            "Em curso",
            started + 300.0,
            false,
        )));
        assert_eq!(
            super::session(&session, |id| (id == "p1").then(|| "Ana Ribeiro".into())),
            "# Retro & planning\n\n\
             - **Kind:** meeting\n\
             - **Started:** 2023-11-14 22:13 UTC\n\
             - **Language:** pt-BR\n\
             - **Tags:** Acme\n\
             - **Attendees:** Ana Ribeiro\n\
             - **Speakers:** Ana, Speaker 2\n\
             \n\
             ## Transcript\n\
             \n\
             - [00:01] Ana: Bom dia.\n\
             - [01:05] Speaker 2: Tudo bem?\n\
             \n\
             ## Notes\n\
             \n\
             - [02:00] Lembrete.\n\
             \n\
             ## Answers\n\
             \n\
             ### [03:00] summary · Resuma\n\
             \n\
             **Decisões**\n"
        );
    }

    #[test]
    fn an_empty_session_is_just_what_it_is() {
        let session = began("   ", "idea", "", 0.0);
        assert_eq!(
            super::session(&session, |_| None),
            "# Untitled session\n\n\
             - **Kind:** idea\n\
             - **Started:** 1970-01-01 00:00 UTC\n"
        );
    }

    #[test]
    fn lines_read_as_they_were_edited_merged_and_split() {
        let started = 1_700_000_000.0;
        let mut session = began("Talk", "meeting", "en", started);
        session.hear_at("A", "hello there", started + 1.0);
        session.hear_at("B", "general kenobi", started + 2.0);
        assert!(session.edit_line("A", started + 1.0, "hello, there"));
        session
            .merge_lines(("A", started + 1.0), ("B", started + 2.0))
            .unwrap();
        session.split_line("A", started + 1.0, 6).unwrap();
        let text = super::session(&session, |_| None);
        assert!(text.contains("- [00:01] A: hello,\n"), "{text}");
        assert!(
            text.contains("- [00:01] A: there general kenobi\n"),
            "{text}"
        );
        assert!(!text.contains("hello there"), "{text}");
        assert!(!text.contains("B:"), "{text}");
    }

    #[test]
    fn unicode_and_markup_are_kept() {
        let started = 1_700_000_000.0;
        let mut session = began("Résumé – 日本語 #1", "meeting", "ja-JP", started);
        session.hear_at("話者 1", "こんにちは <b> & *amigo*", started + 3661.0);
        session.rename_speaker("話者 1", "山田");
        session.timeline.push(Entry::Note(Note {
            id: "n1".into(),
            text: "primeira\nsegunda".into(),
            at: started + 2.0,
        }));
        let text = super::session(&session, |_| None);
        assert!(text.starts_with("# Résumé – 日本語 #1\n\n"), "{text}");
        assert!(text.contains("- **Language:** ja-JP\n"), "{text}");
        assert!(
            text.contains("- [1:01:01] 山田: こんにちは <b> & *amigo*\n"),
            "{text}"
        );
        assert!(text.contains("- [00:02] primeira\n  segunda\n"), "{text}");
    }

    #[test]
    fn people_are_named_by_id_when_the_session_has_no_name() {
        let started = 100.0;
        let records: Vec<Record> = [
            json!({"type": "session", "id": "s1", "title": "Talk", "kind": "meeting",
                "source": LIVE, "language": "en", "started_at": started}),
            json!({"type": "speech", "who": "Speaker 1", "text": "Hi.", "at": started + 1.0}),
            json!({"type": "person", "label": "Speaker 1", "person": "p1", "at": started}),
        ]
        .into_iter()
        .map(record)
        .collect();
        let mut session = Session::restore(&records, Box::new(|_| {})).unwrap();
        session.set_attendee("ghost", true);
        let text = super::session(&session, |id| (id == "p1").then(|| "Ana".into()));
        assert!(text.contains("- **Attendees:** ghost\n"), "{text}");
        assert!(text.contains("- **Speakers:** Ana\n"), "{text}");
        assert!(text.contains("- [00:01] Ana: Hi.\n"), "{text}");
    }

    #[test]
    fn an_answer_without_a_distinct_prompt_is_headed_by_its_action() {
        let kept = answer("a1", "minutes", "minutes", "Corpo.", 61.0, true);
        assert_eq!(label(&kept), "minutes");
        let other = answer("a2", "ask", "E aí?", "Corpo.", 61.0, true);
        assert_eq!(label(&other), "ask · E aí?");
        let bare = answer("a3", "", "Pergunta", "Corpo.", 61.0, true);
        assert_eq!(label(&bare), "Pergunta");
        let empty = answer("a4", "", "", "Corpo.", 61.0, true);
        assert_eq!(label(&empty), "");
    }

    #[test]
    fn stamps_count_from_the_start_and_round_down() {
        assert_eq!(stamp(-1.0), "00:00");
        assert_eq!(stamp(59.9), "00:59");
        assert_eq!(stamp(3600.0), "1:00:00");
        assert_eq!(stamp(3725.999), "1:02:05");
        assert_eq!(date(1_700_000_000.0), "2023-11-14 22:13 UTC");
    }
}
