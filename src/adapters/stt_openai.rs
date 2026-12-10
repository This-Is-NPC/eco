//! POST /audio/transcriptions: the LAN whisper.cpp server, Groq, or OpenAI.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use reqwest::multipart::{Form, Part};
use serde_json::Value;

use crate::adapters::http::{self, Endpoint};
use crate::ports::{Phrase, SAMPLE_RATE, SpeechToText, Transcript, TranscriptionError};

pub fn wav_bytes(pcm: &[i16]) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut buffer = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut buffer, spec).expect("writes to memory");
    for &sample in pcm {
        writer.write_sample(sample).expect("writes to memory");
    }
    writer.finalize().expect("writes to memory");
    buffer.into_inner()
}

pub struct OpenAITranscriber {
    endpoint: Endpoint,
    model: String,
    /// `None` lets the server detect the language of each segment ("auto").
    language: Option<String>,
    vocabulary: Vec<String>,
    /// The server refused `verbose_json` once; ask it for plain text from then on.
    plain: AtomicBool,
}

/// Whisper reads at most 224 tokens of prompt; a byte budget stays well under
/// it, whatever the language, so a long glossary is never cut mid-term.
const MAX_PROMPT_BYTES: usize = 800;

/// The vocabulary as one prompt, comma-separated: whole terms only, while they
/// fit the budget.
fn prompt(vocabulary: &[String]) -> String {
    let mut prompt = String::new();
    for term in vocabulary {
        let added = term.len() + usize::from(!prompt.is_empty()) * 2;
        if prompt.len() + added > MAX_PROMPT_BYTES {
            continue;
        }
        if !prompt.is_empty() {
            prompt.push_str(", ");
        }
        prompt.push_str(term);
    }
    prompt
}

/// Words joined by single spaces: whisper.cpp joins its segments with newlines.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The reply's phrases with their times, or its whole text as one phrase over the clip.
fn phrases(body: &Value, clip: f64) -> Result<Vec<Phrase>, String> {
    let timed = body
        .get("segments")
        .and_then(Value::as_array)
        .map(|segments| {
            segments
                .iter()
                .filter_map(|segment| {
                    let time = |key| segment.get(key).and_then(Value::as_f64);
                    let text = collapse(segment.get("text")?.as_str()?);
                    let start = time("start")?.clamp(0.0, clip);
                    let end = time("end")?.clamp(start, clip);
                    (!text.is_empty()).then_some(Phrase {
                        start,
                        end,
                        text,
                        words: Vec::new(),
                    })
                })
                .collect::<Vec<_>>()
        });
    if let Some(timed) = timed.filter(|t| !t.is_empty()) {
        return Ok(timed);
    }
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .ok_or("the reply has no text")?;
    let text = collapse(text);
    Ok(if text.is_empty() {
        Vec::new()
    } else {
        vec![Phrase {
            start: 0.0,
            end: clip,
            text,
            words: Vec::new(),
        }]
    })
}

impl OpenAITranscriber {
    pub fn new(endpoint: Endpoint, model: &str, language: &str, vocabulary: Vec<String>) -> Self {
        let language = (language != "auto").then(|| language.to_string());
        Self {
            endpoint,
            model: model.into(),
            language,
            vocabulary,
            plain: AtomicBool::new(false),
        }
    }

    async fn request(&self, pcm: &[i16]) -> Result<Vec<Phrase>, TranscriptionError> {
        loop {
            let plain = self.plain.load(Ordering::Relaxed);
            let file = Part::bytes(wav_bytes(pcm))
                .file_name("speech.wav")
                .mime_str("audio/wav")
                .map_err(|e| e.to_string())?;
            let format = if plain { "json" } else { "verbose_json" };
            let mut form = Form::new()
                .text("model", self.model.clone())
                .text("response_format", format);
            if let Some(language) = &self.language {
                form = form.text("language", language.clone());
            }
            let prompt = prompt(&self.vocabulary);
            if !prompt.is_empty() {
                form = form.text("prompt", prompt);
            }
            let response = self
                .endpoint
                .post("audio/transcriptions")
                .multipart(form.part("file", file))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            // Models without segment timings (gpt-4o-transcribe) refuse verbose_json.
            if !plain && response.status() == reqwest::StatusCode::BAD_REQUEST {
                self.plain.store(true, Ordering::Relaxed);
                continue;
            }
            let failed = |e: reqwest::Error| http::transcription_error(&e);
            let body: Value = response
                .error_for_status()
                .map_err(failed)?
                .json()
                .await
                .map_err(failed)?;
            return Ok(phrases(&body, pcm.len() as f64 / f64::from(SAMPLE_RATE))?);
        }
    }
}

impl SpeechToText for OpenAITranscriber {
    fn transcribe<'a>(
        &'a self,
        pcm: &'a [i16],
    ) -> BoxFuture<'a, Result<Transcript, TranscriptionError>> {
        Box::pin(async move {
            let phrases = self.request(pcm).await?;
            Ok(Transcript {
                phrases,
                request: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::adapters::http::testing::serve_once;
    use crate::ports::Refusal;

    async fn transcribe(
        status: u16,
        reply: &str,
        language: &str,
    ) -> (Result<Vec<Phrase>, TranscriptionError>, Vec<u8>) {
        transcribe_with(status, reply, language, Vec::new()).await
    }

    async fn transcribe_with(
        status: u16,
        reply: &str,
        language: &str,
        vocabulary: Vec<String>,
    ) -> (Result<Vec<Phrase>, TranscriptionError>, Vec<u8>) {
        let (base, seen) = serve_once(status, reply.as_bytes().to_vec()).await;
        let endpoint = Endpoint::new(&base, None, Duration::from_secs(5)).unwrap();
        let stt = OpenAITranscriber::new(endpoint, "whisper-1", language, vocabulary);
        let result = stt.transcribe(&vec![0; SAMPLE_RATE as usize]).await;
        let result = result.map(|transcript| transcript.phrases);
        let body = seen.lock().unwrap().body.clone();
        (result, body)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[tokio::test]
    async fn posts_wav_and_returns_text() {
        let (result, body) = transcribe(200, r#"{"text": " olá,\n tudo bem? \n"}"#, "pt").await;
        let whole = Phrase {
            start: 0.0,
            end: 1.0,
            text: "olá, tudo bem?".into(),
            words: Vec::new(),
        };
        assert_eq!(result.unwrap(), [whole]);
        assert!(contains(&body, b"name=\"language\"\r\n\r\npt"));
        assert!(contains(
            &body,
            b"name=\"response_format\"\r\n\r\nverbose_json"
        ));
        let wav = body.windows(4).position(|w| w == b"RIFF").unwrap();
        let reader = hound::WavReader::new(Cursor::new(&body[wav..])).unwrap();
        assert_eq!(
            (reader.spec().sample_rate, reader.spec().channels),
            (SAMPLE_RATE, 1)
        );
    }

    #[tokio::test]
    async fn classifies_http_errors() {
        for (status, refusal) in [
            (401, Some(Refusal::Credential)),
            (402, Some(Refusal::Credential)),
            (403, Some(Refusal::Credential)),
            (404, Some(Refusal::NotFound)),
            (500, None),
            (503, None),
        ] {
            let (result, _) = transcribe(status, "no", "pt").await;
            assert_eq!(result.unwrap_err().refusal, refusal, "{status}");
        }
    }

    #[tokio::test]
    async fn a_silent_clip_or_a_reply_without_text_says_so() {
        let (result, _) = transcribe(200, r#"{"text": " \n "}"#, "pt").await;
        assert_eq!(result.unwrap(), []);
        let (result, _) = transcribe(200, r#"{"segments": []}"#, "pt").await;
        assert_eq!(result.unwrap_err().why, "the reply has no text");
    }

    #[tokio::test]
    async fn auto_language_is_left_to_the_server() {
        let (result, body) = transcribe(200, r#"{"text": "hello"}"#, "auto").await;
        assert_eq!(result.unwrap()[0].text, "hello");
        assert!(!contains(&body, b"name=\"language\""));
        assert!(!contains(&body, b"name=\"prompt\""));
    }

    #[tokio::test]
    async fn a_glossary_is_sent_as_the_prompt() {
        let (result, body) = transcribe_with(
            200,
            r#"{"text": "Kubernetes"}"#,
            "pt",
            vec!["Kubernetes".into(), "São Paulo".into()],
        )
        .await;
        assert_eq!(result.unwrap()[0].text, "Kubernetes");
        assert!(
            contains(
                &body,
                "name=\"prompt\"\r\n\r\nKubernetes, São Paulo".as_bytes()
            ),
            "{}",
            String::from_utf8_lossy(&body)
        );
    }

    #[test]
    fn a_glossary_over_the_budget_is_cut_to_whole_terms() {
        let vocabulary: Vec<String> = (0..100).map(|number| format!("term{number:03}")).collect();
        let joined = prompt(&vocabulary);
        assert!(joined.len() <= MAX_PROMPT_BYTES);
        assert!(joined.starts_with("term000, term001"));
        assert!(vocabulary.iter().any(|term| joined.ends_with(term)));
        // Every term in it is whole.
        for term in joined.split(", ") {
            assert!(vocabulary.contains(&term.to_string()), "{term}");
        }
        assert_eq!(prompt(&[]), "");
        assert_eq!(prompt(&["x".repeat(MAX_PROMPT_BYTES + 1)]), "");
    }

    #[tokio::test]
    async fn segments_become_timed_phrases_within_the_clip() {
        let reply = r#"{"text": "Oi. Tudo bem?", "segments": [
            {"start": 0.0, "end": 0.4, "text": " Oi."},
            {"start": 0.4, "end": 0.42, "text": "  "},
            {"start": 0.5, "end": 1.7, "text": " Tudo\n bem?"}
        ]}"#;
        let (result, _) = transcribe(200, reply, "pt").await;
        let phrase = |start, end, text: &str| Phrase {
            start,
            end,
            text: text.into(),
            words: Vec::new(),
        };
        assert_eq!(
            result.unwrap(),
            [phrase(0.0, 0.4, "Oi."), phrase(0.5, 1.0, "Tudo bem?")]
        );
    }

    #[tokio::test]
    async fn a_server_refusing_segments_is_asked_for_text_from_then_on() {
        let (base, _) = serve_once(400, b"verbose_json unsupported".to_vec()).await;
        let endpoint = Endpoint::new(&base, None, Duration::from_secs(5)).unwrap();
        let stt = OpenAITranscriber::new(endpoint, "gpt-4o-transcribe", "pt", Vec::new());
        // The retry finds the one-shot server gone: still an error, but remembered.
        assert!(
            stt.transcribe(&vec![0; SAMPLE_RATE as usize])
                .await
                .is_err()
        );
        assert!(stt.plain.load(Ordering::Relaxed));
    }
}
