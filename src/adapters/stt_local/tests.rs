//! The mel features, the language and prompt mapping, the decoder's
//! safeguards and the bundle install, on fakes; the real model runs in the
//! ignored test below.

use std::collections::VecDeque;
use std::path::Path;

use serde_json::{Value, json};
use tokenizers::pre_tokenizers::byte_level::ByteLevel;

use super::*;
use crate::adapters::http;

// ---- A tokenizer like whisper's, small enough to read --------------------

/// A byte-level tokenizer with whisper's special tokens and "hello".
fn tiny_tokenizer() -> Tokenizer {
    let specials = [
        "<|en|>",
        "<|pt|>",
        "<|ja|>",
        "<|endoftext|>",
        "<|startoftranscript|>",
        "<|transcribe|>",
        "<|notimestamps|>",
        "<|nospeech|>",
        "<|0.00|>",
    ];
    let mut vocab = serde_json::Map::new();
    for (id, ch) in ByteLevel::alphabet().into_iter().enumerate() {
        vocab.insert(ch.to_string(), json!(id));
    }
    let first = vocab.len();
    for (offset, token) in specials.iter().chain(["hello"].iter()).enumerate() {
        vocab.insert((*token).into(), json!(first + offset));
    }
    let added: Vec<Value> = specials
        .iter()
        .enumerate()
        .map(|(offset, token)| {
            json!({
                "id": first + offset, "content": token, "single_word": false,
                "lstrip": false, "rstrip": false, "normalized": false, "special": true,
            })
        })
        .collect();
    let json = json!({
        "added_tokens": added,
        "normalizer": null,
        "pre_tokenizer": {"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": true, "use_regex": true},
        "model": {"type": "BPE", "vocab": vocab, "merges": []},
    });
    Tokenizer::from_bytes(json.to_string()).unwrap()
}

fn id(tokenizer: &Tokenizer, token: &str) -> u32 {
    tokenizer.token_to_id(token).unwrap()
}

/// The decoder's settings in English, with the tiny tokenizer.
fn settings(language: Language) -> Settings {
    let tokenizer = tiny_tokenizer();
    Settings {
        start: id(&tokenizer, "<|startoftranscript|>"),
        end: id(&tokenizer, "<|endoftext|>"),
        no_speech: Some(id(&tokenizer, "<|nospeech|>")),
        languages: language_candidates(&tokenizer),
        prefix: vec![
            id(&tokenizer, "<|transcribe|>"),
            id(&tokenizer, "<|notimestamps|>"),
        ],
        suppressed: HashSet::new(),
        max_tokens: 8,
        language,
        tokenizer,
    }
}

// ---- The decoder, on a fake engine -------------------------------------

/// An engine answering from a script and keeping what it was asked.
#[derive(Default)]
struct Fake {
    replies: VecDeque<Vec<f32>>,
    calls: Vec<(Vec<u32>, bool)>,
}

impl Fake {
    fn new(replies: Vec<Vec<f32>>) -> Self {
        Self {
            replies: replies.into(),
            calls: Vec::new(),
        }
    }
}

impl Engine for Fake {
    fn logits(&mut self, tokens: &[u32], start: bool) -> Result<Vec<f32>, TranscriptionError> {
        self.calls.push((tokens.to_vec(), start));
        Ok(self.replies.pop_front().unwrap_or_default())
    }
}

/// Logits over `size` tokens, all `floor`, those `scored` set.
fn logits(size: usize, floor: f32, scored: &[(u32, f32)]) -> Vec<f32> {
    let mut logits = vec![floor; size];
    for &(token, score) in scored {
        logits[token as usize] = score;
    }
    logits
}

#[test]
fn a_language_code_is_reduced_to_its_base() {
    assert_eq!(language_code("pt-BR"), "pt");
    assert_eq!(language_code("EN_us"), "en");
    assert_eq!(language_code("ja"), "ja");
    assert_eq!(language_code(""), "");
}

#[test]
fn a_language_falls_back_to_english_and_languages_are_what_the_tokenizer_has() {
    let tokenizer = tiny_tokenizer();
    let token = |language| language_token(&tokenizer, language);
    assert_eq!(token("pt-BR"), Some(id(&tokenizer, "<|pt|>")));
    assert_eq!(token("ja"), Some(id(&tokenizer, "<|ja|>")));
    // Whisper has no German here: English.
    assert_eq!(token("de"), Some(id(&tokenizer, "<|en|>")));
    let mut expected = [
        id(&tokenizer, "<|en|>"),
        id(&tokenizer, "<|pt|>"),
        id(&tokenizer, "<|ja|>"),
    ];
    expected.sort_unstable();
    assert_eq!(language_candidates(&tokenizer), expected);
}

#[test]
fn a_glossary_prompt_fits_or_is_left_out_whole() {
    let tokenizer = tiny_tokenizer();
    let vocabulary = ["hello".to_string()];
    assert!(prompt_tokens(&tokenizer, &[], 10).is_empty());
    assert!(!prompt_tokens(&tokenizer, &vocabulary, 10).is_empty());
    // No room: none, never half a term.
    assert!(prompt_tokens(&tokenizer, &vocabulary, 0).is_empty());
}

#[test]
fn the_likeliest_token_that_is_not_suppressed_wins() {
    let logits = logits(5, -1.0, &[(1, 3.0), (2, 2.0)]);
    assert_eq!(pick(&logits, &HashSet::new()), Some(1));
    assert_eq!(pick(&logits, &HashSet::from([1])), Some(2));
    let all = HashSet::from([0, 1, 2, 3, 4]);
    assert_eq!(pick(&logits, &all), None);
}

#[test]
fn no_speech_is_a_probability_over_every_token() {
    let logits = logits(3, 0.0, &[(2, 10.0)]);
    assert!(no_speech_probability(&logits, 2) > 0.99);
    assert!(no_speech_probability(&logits, 0) < 0.001);
    // A token the model does not have is never heard.
    assert_eq!(no_speech_probability(&logits, 3), 0.0);
}

#[test]
fn a_repeating_tail_is_a_loop_and_text_is_not() {
    assert!(looping(&[7; 32]));
    assert!(looping(&[1, 2, 3].repeat(12)));
    assert!(!looping(&[
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16
    ]));
    assert!(!looping(&[1]));
}

#[test]
fn a_silent_clip_is_heard_as_no_speech() {
    let mut settings = settings(Language::Fixed(0));
    let mut engine = Fake::new(vec![logits(
        300,
        -5.0,
        &[(settings.no_speech.unwrap(), 10.0)],
    )]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "");
    // It stopped at the first step: nothing was said.
    assert_eq!(engine.calls.len(), 1);
    assert!(engine.calls[0].1, "the prompt started the decoder");
    settings.no_speech = None;
    let mut engine = Fake::new(vec![
        logits(300, -5.0, &[(settings.end, 10.0)]),
        logits(300, -5.0, &[(settings.end, 10.0)]),
    ]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "");
    assert_eq!(engine.calls.len(), 1);
}

#[test]
fn the_end_of_text_ends_the_answer_and_a_loop_is_cut() {
    let settings = settings(Language::Fixed(0));
    let hello = id(&settings.tokenizer, "hello");
    let mut engine = Fake::new(vec![
        logits(300, -5.0, &[(hello, 10.0)]),
        logits(300, -5.0, &[(settings.end, 10.0)]),
    ]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "hello");
    assert_eq!(engine.calls.len(), 2);
    // The same token over and over stops at the cap, or when it loops.
    let mut engine = Fake::new(vec![logits(300, -5.0, &[(hello, 10.0)]); 100]);
    assert_eq!(
        hear(&mut engine, &settings).unwrap(),
        "hello hello hello hello"
    );
    let mut settings = settings;
    settings.max_tokens = 2;
    let mut engine = Fake::new(vec![logits(300, -5.0, &[(hello, 10.0)]); 100]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "hello hello");
}

#[test]
fn a_suppressed_token_is_never_said() {
    let mut settings = settings(Language::Fixed(0));
    let hello = id(&settings.tokenizer, "hello");
    settings.suppressed.insert(hello);
    let mut engine = Fake::new(vec![logits(
        300,
        -5.0,
        &[(hello, 10.0), (settings.end, 5.0)],
    )]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "");
    assert_eq!(engine.calls.len(), 1);
}

#[test]
fn the_language_is_detected_before_the_prompt_when_it_is_auto() {
    let settings = settings(Language::Detect);
    let pt = id(&settings.tokenizer, "<|pt|>");
    let hello = id(&settings.tokenizer, "hello");
    let mut engine = Fake::new(vec![
        logits(
            300,
            -5.0,
            &[(pt, 10.0), (id(&settings.tokenizer, "<|en|>"), 1.0)],
        ),
        logits(300, -5.0, &[(hello, 10.0)]),
        logits(300, -5.0, &[(settings.end, 10.0)]),
    ]);
    assert_eq!(hear(&mut engine, &settings).unwrap(), "hello");
    assert_eq!(engine.calls[0], (vec![settings.start], true));
    assert_eq!(
        engine.calls[1],
        (
            [
                settings.start,
                pt,
                id(&settings.tokenizer, "<|transcribe|>"),
                id(&settings.tokenizer, "<|notimestamps|>")
            ]
            .to_vec(),
            true
        )
    );
}

#[test]
fn language_detection_without_language_tokens_says_so() {
    let mut settings = settings(Language::Detect);
    settings.languages.clear();
    let mut engine = Fake::new(vec![logits(300, 0.0, &[])]);
    let error = hear(&mut engine, &settings).unwrap_err();
    assert!(error.why.contains("knows no language"), "{}", error.why);
}

// ---- The mel spectrogram ------------------------------------------------

#[test]
fn the_mel_is_thirty_seconds_wide_and_silence_is_flat() {
    let mel = log_mel(&[]);
    assert_eq!(mel.len(), 80 * whisper::N_FRAMES);
    assert!(mel.iter().all(|value| value.is_finite()));
    assert!(mel.windows(2).all(|pair| pair[0] == pair[1]));
    // A short clip is padded to the same window, never trimmed.
    assert_eq!(log_mel(&vec![100; 16_000]).len(), 80 * whisper::N_FRAMES);
}

#[test]
fn a_tone_peaks_in_the_mel_bin_near_its_pitch() {
    let tone: Vec<i16> = (0..16_000)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE as f32;
            (8_000.0 * (2.0 * std::f32::consts::PI * 1_000.0 * t).sin()) as i16
        })
        .collect();
    let mel = log_mel(&tone);
    let frame = 50;
    let bin = (0..80)
        .max_by(|&a, &b| {
            mel[a * whisper::N_FRAMES + frame].total_cmp(&mel[b * whisper::N_FRAMES + frame])
        })
        .unwrap();
    let centers = mel_frequencies(82, 0.0, SAMPLE_RATE as f32 / 2.0);
    let nearest = (0..80)
        .min_by(|&a, &b| {
            (centers[a + 1] - 1_000.0)
                .abs()
                .total_cmp(&(centers[b + 1] - 1_000.0).abs())
        })
        .unwrap();
    assert!(
        bin.abs_diff(nearest) <= 1,
        "peak {bin}, 1 kHz is bin {nearest}"
    );
    // Far from the tone, the floor is lower.
    assert!(mel[bin * whisper::N_FRAMES + frame] > mel[frame]);
}

// ---- The bundle ---------------------------------------------------------

#[tokio::test]
async fn a_verified_bundle_is_not_downloaded_again() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.bin"), b"abc").unwrap();
    let sha = digest::hex(b"abc");
    let files = [("a.bin", 3, sha.as_str())];
    let client = http::client(None).unwrap();
    // Nothing listens there: an attempt would fail.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let done = install_from(&client, dir.path(), &base, &files).await;
    assert_eq!(
        done.unwrap(),
        format!("{} is up to date", dir.path().display())
    );
}

#[tokio::test]
async fn a_missing_file_is_downloaded_and_checked() {
    let (base, seen) = http::testing::serve(vec![(200, None, b"abc".to_vec())]).await;
    let dir = tempfile::tempdir().unwrap();
    let sha = digest::hex(b"abc");
    let files = [("a.bin", 3, sha.as_str())];
    let client = http::client(None).unwrap();
    let done = install_from(&client, dir.path(), &base, &files).await;
    assert_eq!(done.unwrap(), format!("saved {}", dir.path().display()));
    assert_eq!(std::fs::read(dir.path().join("a.bin")).unwrap(), b"abc");
    assert!(seen.lock().unwrap().head.starts_with("GET /v1/a.bin "));
}

#[tokio::test]
async fn only_the_files_that_are_missing_or_wrong_are_fetched() {
    let (base, seen) = http::testing::serve(vec![(200, None, b"bee".to_vec())]).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.bin"), b"abc").unwrap();
    let (sha, other) = (digest::hex(b"abc"), digest::hex(b"bee"));
    let files = [("a.bin", 3, sha.as_str()), ("b.bin", 3, other.as_str())];
    let client = http::client(None).unwrap();
    install_from(&client, dir.path(), &base, &files)
        .await
        .unwrap();
    assert_eq!(std::fs::read(dir.path().join("b.bin")).unwrap(), b"bee");
    // One request, for b.bin only.
    assert!(seen.lock().unwrap().head.starts_with("GET /v1/b.bin "));
}

#[tokio::test]
async fn a_checksum_mismatch_writes_nothing_and_keeps_the_old_file() {
    let (base, _) = http::testing::serve(vec![(200, None, b"evil".to_vec())]).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.bin"), b"old").unwrap();
    let sha = digest::hex(b"abc");
    let files = [("a.bin", 4, sha.as_str())];
    let client = http::client(None).unwrap();
    let error = install_from(&client, dir.path(), &base, &files)
        .await
        .unwrap_err();
    assert!(error.why.contains("checksum mismatch"), "{}", error.why);
    assert_eq!(std::fs::read(dir.path().join("a.bin")).unwrap(), b"old");
    assert!(!dir.path().join("a.bin.tmp").exists());
    // Nothing existed: still nothing.
    let empty = tempfile::tempdir().unwrap();
    let (base, _) = http::testing::serve(vec![(200, None, b"evil".to_vec())]).await;
    let error = install_from(&client, empty.path(), &base, &files)
        .await
        .unwrap_err();
    assert!(error.why.contains("checksum mismatch"), "{}", error.why);
    assert!(!empty.path().join("a.bin").exists());
}

#[tokio::test]
async fn a_body_of_another_size_is_refused() {
    let sha = digest::hex(b"abc");
    let files = [("a.bin", 3, sha.as_str())];
    let client = http::client(None).unwrap();
    // Longer than the pinned size: stopped while streaming.
    let (base, _) = http::testing::serve(vec![(200, None, b"abcd".to_vec())]).await;
    let dir = tempfile::tempdir().unwrap();
    let error = install_from(&client, dir.path(), &base, &files)
        .await
        .unwrap_err();
    assert!(
        error.why.contains("longer than its 3 bytes"),
        "{}",
        error.why
    );
    assert!(!dir.path().join("a.bin").exists());
    // Shorter, with its own checksum: the size says so.
    let (base, _) = http::testing::serve(vec![(200, None, b"ab".to_vec())]).await;
    let short = digest::hex(b"ab");
    let files = [("a.bin", 3, short.as_str())];
    let error = install_from(&client, dir.path(), &base, &files)
        .await
        .unwrap_err();
    assert!(error.why.contains("is 2 bytes, not 3"), "{}", error.why);
}

#[tokio::test]
async fn an_http_error_writes_nothing() {
    for status in [404u16, 500] {
        let (base, _) = http::testing::serve(vec![(status, None, b"no".to_vec())]).await;
        let dir = tempfile::tempdir().unwrap();
        let sha = digest::hex(b"abc");
        let files = [("a.bin", 3, sha.as_str())];
        let client = http::client(None).unwrap();
        let error = install_from(&client, dir.path(), &base, &files)
            .await
            .unwrap_err();
        assert!(error.why.contains(&status.to_string()), "{}", error.why);
        assert!(!dir.path().join("a.bin").exists());
    }
}

#[tokio::test]
async fn a_download_that_breaks_off_writes_nothing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 2048];
        let _ = socket.read(&mut buffer).await;
        // Half the body it promised, then the connection closes.
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 6\r\n\r\nabc")
            .await
            .unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let sha = digest::hex(b"abcdef");
    let files = [("a.bin", 6, sha.as_str())];
    let client = http::client(None).unwrap();
    let error = install_from(&client, dir.path(), &base, &files)
        .await
        .unwrap_err();
    assert!(error.why.contains("download failed"), "{}", error.why);
    assert!(!dir.path().join("a.bin").exists());
    assert!(!dir.path().join("a.bin.tmp").exists());
}

// ---- Config and loading -------------------------------------------------

#[test]
fn a_local_provider_is_recognized_by_its_address() {
    for local in ["local", "local/", " local ", "local//"] {
        assert!(is_local(local), "{local}");
    }
    for remote in ["http://local", "wss://lan", "", "LOCAL"] {
        assert!(!is_local(remote), "{remote}");
    }
}

#[test]
fn the_bundle_is_set_up_only_for_a_registered_local_transcription_model() {
    let config = |value: Value| Config::from_value(value).unwrap();
    let local = json!({
        "providers": [{"name": "on-device", "base_url": "local"}],
        "models": [{"name": "small", "type": "transcription", "provider": "on-device", "model": "whisper-base"}],
    });
    assert!(configured(&config(local)));
    // A provider alone downloads nothing.
    assert!(!configured(&config(json!({
        "providers": [{"name": "on-device", "base_url": "local"}],
    }))));
    // Another provider does not.
    assert!(!configured(&config(json!({
        "providers": [{"name": "lan", "base_url": "http://lan:8080/v1"}],
        "models": [{"name": "w", "type": "transcription", "provider": "lan", "model": "whisper-1"}],
    }))));
}

#[test]
fn a_local_model_loads_only_from_a_complete_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let error = LocalWhisper::load(dir.path(), "whisper-large", "en", &[])
        .err()
        .unwrap();
    assert!(error.why.contains("unknown local transcription model"));
    let error = LocalWhisper::load(dir.path(), "whisper-base", "en", &[])
        .err()
        .unwrap();
    assert!(error.why.contains("run `eco setup`"), "{}", error.why);
    assert!(error.why.contains(CONFIG_FILE), "{}", error.why);
}

#[test]
fn a_broken_bundle_says_which_file() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: &[u8]| std::fs::write(dir.path().join(name), bytes).unwrap();
    write(MODEL_FILE, b"not weights");
    write(TOKENIZER_FILE, b"not a tokenizer");
    write(CONFIG_FILE, b"not json");
    let load = || LocalWhisper::load(dir.path(), "whisper-base", "en", &[]);
    assert!(load().err().unwrap().why.contains(CONFIG_FILE));
    write(
        CONFIG_FILE,
        json!({
            "num_mel_bins": 80, "max_source_positions": 1500, "d_model": 512,
            "encoder_attention_heads": 8, "encoder_layers": 1, "vocab_size": 16,
            "max_target_positions": 448, "decoder_attention_heads": 8, "decoder_layers": 1,
        })
        .to_string()
        .as_bytes(),
    );
    assert!(load().err().unwrap().why.contains(TOKENIZER_FILE));
    // A tokenizer that is not whisper's is refused before the weights are read.
    write(
        TOKENIZER_FILE,
        b"{\"model\":{\"type\":\"BPE\",\"vocab\":{},\"merges\":[]},\"added_tokens\":[]}",
    );
    assert!(load().err().unwrap().why.contains("<|startoftranscript|>"));
    write(TOKENIZER_FILE, tiny_json().as_bytes());
    // The weights are the last: candle says why they do not load.
    let error = load().err().unwrap();
    assert!(
        error.why.starts_with("the local transcription stopped:"),
        "{}",
        error.why
    );
}

/// The tiny tokenizer as the file writes it.
fn tiny_json() -> String {
    tiny_tokenizer().to_string(false).unwrap()
}

#[test]
fn silence_is_no_samples_or_only_zeros() {
    assert!(is_silent(&[]));
    assert!(is_silent(&[0, 0, 0]));
    assert!(!is_silent(&[0, 1, 0]));
    assert!(!is_silent(&[-1]));
}

#[test]
fn a_clip_is_heard_in_thirty_second_windows() {
    let mut heard = Vec::new();
    let pcm = vec![1i16; whisper::N_SAMPLES + 1];
    let phrases = windows(&pcm, |part| {
        heard.push(part.len());
        Ok(if heard.len() == 1 {
            " first ".into()
        } else {
            "second".into()
        })
    })
    .unwrap();
    assert_eq!(heard, [whisper::N_SAMPLES, 1]);
    assert_eq!(phrases.len(), 2);
    assert_eq!((phrases[0].start, phrases[0].end), (0.0, 30.0));
    assert_eq!(phrases[0].text, "first");
    assert_eq!(phrases[1].start, 30.0);
    assert_eq!(phrases[1].text, "second");
    // A window that says nothing makes no phrase.
    assert!(windows(&[1, 2], |_| Ok(String::new())).unwrap().is_empty());
    // Silence is never heard.
    let mut calls = 0;
    let none = windows(&[0; 100], |_| {
        calls += 1;
        Ok("x".into())
    })
    .unwrap();
    assert!(none.is_empty());
    assert_eq!(calls, 0);
    // A window that fails fails the clip.
    let error = windows(&[1, 2], |_| Err(failed("down"))).unwrap_err();
    assert_eq!(error.why, "down");
}

// ---- The real model ------------------------------------------------------

/// Load the real bundle, transcribe a tone and print the text and latency;
/// the decoder must not loop. Needs the downloaded bundle:
/// `ECO_LOCAL_STT_DIR=... cargo test --lib stt_local -- --ignored --nocapture`
#[tokio::test]
#[ignore = "needs the whisper-base bundle in ECO_LOCAL_STT_DIR"]
async fn the_real_bundle_hears_a_tone_without_looping() {
    let dir = std::env::var("ECO_LOCAL_STT_DIR")
        .expect("set ECO_LOCAL_STT_DIR to the whisper-base bundle");
    let started = std::time::Instant::now();
    let whisper =
        LocalWhisper::load(Path::new(&dir), "whisper-base", "en", &[]).expect("the bundle loads");
    eprintln!("loaded in {:?}", started.elapsed());
    let tone: Vec<i16> = (0..SAMPLE_RATE)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE as f32;
            (8_000.0 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()) as i16
        })
        .collect();
    let started = std::time::Instant::now();
    let phrases = whisper
        .inner
        .transcribe(&tone)
        .expect("the tone transcribes");
    eprintln!("{:?} in {:?}", phrases, started.elapsed());
    assert!(
        phrases
            .iter()
            .all(|phrase| phrase.text.chars().count() < 200),
        "the decoder looped: {phrases:?}"
    );
}
