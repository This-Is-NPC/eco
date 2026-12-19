//! The LLM transcript cleaner: one chat model rewrites a finalized line,
//! within a deadline, and the safety vetoes refuse anything it lost.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;

use crate::domain::cleanup_safety::{self, CleanupDecision};
use crate::ports::{Chunk, CleanupError, LanguageModel, Message, TranscriptCleaner};

/// What the cleaner is told, once: what to remove and what never to touch.
const INSTRUCTIONS: &str = "You clean one utterance of speech-to-text output. \
Return only the cleaned utterance, with no quotes, label, explanation or answer. \
Keep the language it was said in: never translate it. \
Remove only filler words, stutters, false starts and spoken self-corrections. \
Fix punctuation and capitalization. \
Keep every number, negation, name, URL, email, file path, command-line flag and code identifier exactly as it is. \
Never add words or facts that were not said. \
Never answer, summarize or comment on the utterance.";

/// A cleaner that asks one chat model to clean each line, giving up after
/// `timeout`: a line that takes longer, fails or trips a veto stays as it was.
pub struct LlmTranscriptCleaner {
    llm: Arc<dyn LanguageModel>,
    model: String,
    timeout: Duration,
}

impl LlmTranscriptCleaner {
    pub fn new(llm: Arc<dyn LanguageModel>, model: String, timeout: Duration) -> Self {
        Self {
            llm,
            model,
            timeout,
        }
    }
}

/// What the cleaner is asked, for a line in `language` that must keep `protected`.
fn request(text: &str, language: &str, protected: &[String]) -> Vec<Message> {
    let mut instructions = INSTRUCTIONS.to_string();
    let terms: Vec<&str> = protected
        .iter()
        .map(|term| term.trim())
        .filter(|term| !term.is_empty())
        .collect();
    if !terms.is_empty() {
        instructions.push_str(" Keep these terms exactly as written if they appear: ");
        instructions.push_str(&terms.join(", "));
        instructions.push('.');
    }
    let language = match language {
        "" | "auto" => "the utterance's own language".to_string(),
        code => format!("{code}, or the utterance's own if it is another"),
    };
    vec![
        Message {
            role: "system",
            content: instructions,
            cache: false,
        },
        Message {
            role: "user",
            content: format!("Language: {language}\nUtterance:\n{text}"),
            cache: false,
        },
    ]
}

impl TranscriptCleaner for LlmTranscriptCleaner {
    fn clean<'a>(
        &'a self,
        text: &'a str,
        language: &'a str,
        protected: &'a [String],
    ) -> BoxFuture<'a, Result<String, CleanupError>> {
        Box::pin(async move {
            let mut stream = self
                .llm
                .stream(&self.model, request(text, language, protected));
            let answer = async {
                let mut out = String::new();
                while let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(Chunk::Text(piece)) => out.push_str(&piece),
                        Ok(Chunk::Thinking(_) | Chunk::Usage(_)) => {}
                        Err(failure) => return Err(CleanupError(failure.why)),
                    }
                }
                Ok(out)
            };
            let answer = tokio::time::timeout(self.timeout, answer)
                .await
                .map_err(|_| CleanupError("the cleanup model took too long".into()))??;
            match cleanup_safety::verify(text, &answer, protected) {
                CleanupDecision::Accept(cleaned) => Ok(cleaned),
                CleanupDecision::Veto(reason) => Err(CleanupError(reason.to_string())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures::stream::{self, BoxStream};

    use super::*;
    use crate::ports::CompletionError;

    type Calls = Arc<Mutex<Vec<(String, Vec<Message>)>>>;

    #[derive(Clone)]
    struct FakeLlm {
        calls: Calls,
        deltas: Vec<&'static str>,
        fail: bool,
        delay: Duration,
    }

    impl FakeLlm {
        fn saying(deltas: &[&'static str]) -> Self {
            Self {
                calls: Calls::default(),
                deltas: deltas.to_vec(),
                fail: false,
                delay: Duration::ZERO,
            }
        }
    }

    impl LanguageModel for FakeLlm {
        fn stream(
            &self,
            model: &str,
            messages: Vec<Message>,
        ) -> BoxStream<'static, Result<Chunk, CompletionError>> {
            self.calls.lock().unwrap().push((model.into(), messages));
            let mut items: Vec<Result<Chunk, CompletionError>> = self
                .deltas
                .iter()
                .map(|delta| Ok(Chunk::Text((*delta).into())))
                .collect();
            items.push(Ok(Chunk::Usage(crate::ports::Usage {
                prompt_tokens: 1,
                cached_tokens: 0,
                cost_usd: None,
            })));
            if self.fail {
                items.push(Err(CompletionError::new("429: rate limited")));
            }
            let delay = self.delay;
            stream::iter(items)
                .then(move |item| async move {
                    tokio::time::sleep(delay).await;
                    item
                })
                .boxed()
        }
    }

    fn cleaner(llm: &FakeLlm, timeout: Duration) -> LlmTranscriptCleaner {
        LlmTranscriptCleaner::new(Arc::new(llm.clone()), "cleanup/model".into(), timeout)
    }

    #[tokio::test]
    async fn the_line_is_cleaned_in_its_language_and_protected_terms_are_named() {
        let llm = FakeLlm::saying(&["Olá, ", "tudo bem?"]);
        let protected = vec!["Kubernetes".to_string(), " ".to_string()];
        let cleaned = cleaner(&llm, Duration::from_secs(1))
            .clean("olá ,  tudo bem", "pt-BR", &protected)
            .await
            .unwrap();
        assert_eq!(cleaned, "Olá, tudo bem?");
        let calls = llm.calls.lock().unwrap();
        assert_eq!(calls[0].0, "cleanup/model");
        let messages = &calls[0].1;
        assert_eq!(messages[0].role, "system");
        for told in [
            "never translate",
            "Keep every number, negation",
            "Kubernetes",
        ] {
            assert!(
                messages[0].content.contains(told),
                "{}",
                messages[0].content
            );
        }
        assert!(messages[1].content.contains("pt-BR"));
        assert!(messages[1].content.contains("olá ,  tudo bem"));
    }

    #[tokio::test]
    async fn a_line_with_no_language_is_cleaned_in_its_own() {
        let llm = FakeLlm::saying(&["Hello."]);
        cleaner(&llm, Duration::from_secs(1))
            .clean("hello", "auto", &[])
            .await
            .unwrap();
        let calls = llm.calls.lock().unwrap();
        assert!(calls[0].1[1].content.contains("own language"));
    }

    #[tokio::test]
    async fn a_vetoed_candidate_is_an_error() {
        for (raw, answer) in [
            ("Não vou enviar.", "Vou enviar."),
            ("São 42 reais.", "São reais."),
            ("Olá.", ""),
        ] {
            let llm = FakeLlm::saying(&[answer]);
            let failure = cleaner(&llm, Duration::from_secs(1))
                .clean(raw, "pt", &[])
                .await
                .unwrap_err();
            assert!(!failure.0.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_model_times_out() {
        let mut llm = FakeLlm::saying(&["Olá."]);
        llm.delay = Duration::from_secs(5);
        let failure = cleaner(&llm, Duration::from_millis(100))
            .clean("olá", "pt", &[])
            .await
            .unwrap_err();
        assert!(failure.0.contains("took too long"), "{}", failure.0);
    }

    #[tokio::test]
    async fn a_model_error_is_an_error() {
        let mut llm = FakeLlm::saying(&["Olá."]);
        llm.fail = true;
        let failure = cleaner(&llm, Duration::from_secs(1))
            .clean("olá", "pt", &[])
            .await
            .unwrap_err();
        assert_eq!(failure.0, "429: rate limited");
    }
}
