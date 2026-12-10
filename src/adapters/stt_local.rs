//! The on-device Whisper transcriber through candle: 16 kHz PCM in memory to
//! 80-bin log-mel features, the encoder, and a greedy decoder. The bundle is
//! downloaded on demand and checked by checksum, never shipped with eco.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use candle_core::{DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::model::Whisper;
use candle_transformers::models::whisper::{self, Config as WhisperConfig};
use futures::StreamExt;
use futures::future::BoxFuture;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;
use sha2::{Digest, Sha256};
use tokenizers::Tokenizer;

use crate::adapters::digest;
use crate::config::{Config, ModelType};
use crate::paths;
use crate::ports::{Phrase, SAMPLE_RATE, SpeechToText, Transcript, TranscriptionError};

/// The local transcription models eco runs on this device.
pub const MODELS: [&str; 1] = ["whisper-base"];

/// The model's weights.
pub const MODEL_FILE: &str = "model.safetensors";
/// The model's architecture.
pub const CONFIG_FILE: &str = "config.json";
/// The model's tokenizer.
pub const TOKENIZER_FILE: &str = "tokenizer.json";

/// Where `openai/whisper-base`'s files are published.
pub const BUNDLE_URL: &str = "https://huggingface.co/openai/whisper-base/resolve/main";

/// The bundle's files, each with its size in bytes and its SHA-256:
/// `openai/whisper-base` is MIT code with Apache-2.0 weights.
pub const BUNDLE_FILES: [(&str, u64, &str); 3] = [
    (
        MODEL_FILE,
        290_403_936,
        "07cadb9f25677c8d50df603e66a98fbd842cce45047139baeb16e6219a1e807b",
    ),
    (
        CONFIG_FILE,
        1_983,
        "a153c53883a6799b6f056b4a8d1a515c9926d03994682ba88a7616618d7da0c1",
    ),
    (
        TOKENIZER_FILE,
        2_480_466,
        "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
    ),
];

fn failed(why: impl Into<String>) -> TranscriptionError {
    TranscriptionError::new(why.into())
}

/// A candle failure while the model runs.
fn stopped(error: candle_core::Error) -> TranscriptionError {
    failed(format!("the local transcription stopped: {error}"))
}

/// Whether `base_url` names the on-device transcriber: `local`, or `local/`.
pub fn is_local(base_url: &str) -> bool {
    base_url.trim().trim_end_matches('/') == "local"
}

/// Where the whisper-base bundle lives: the eco data directory's
/// `models/whisper-base`.
pub fn model_dir() -> PathBuf {
    paths::downloaded_model("whisper-base")
}

/// Whether `config` registers a transcription model served by a local provider,
/// which is when `eco setup` downloads the bundle.
pub fn configured(config: &Config) -> bool {
    config.models.iter().any(|model| {
        model.kind == ModelType::Transcription
            && config
                .provider(&model.provider)
                .is_some_and(|(provider, _)| is_local(&provider.base_url))
    })
}

// ---- The bundle ----------------------------------------------------------

/// Download and check the whisper-base bundle into `dir` unless it is there
/// already; nothing is written when a download fails or a file has another
/// checksum.
pub async fn install(client: &reqwest::Client, dir: &Path) -> Result<String, TranscriptionError> {
    install_from(client, dir, BUNDLE_URL, &BUNDLE_FILES).await
}

/// `install` from `base_url`, each file of `files` at `base_url/<name>`.
async fn install_from(
    client: &reqwest::Client,
    dir: &Path,
    base_url: &str,
    files: &[(&str, u64, &str)],
) -> Result<String, TranscriptionError> {
    let mut saved = false;
    for (name, size, sha256) in files {
        let target = dir.join(*name);
        if std::fs::read(&target).is_ok_and(|bytes| digest::matches(&bytes, sha256)) {
            continue;
        }
        let url = format!("{}/{name}", base_url.trim_end_matches('/'));
        let response = client
            .get(&url)
            .send()
            .await
            .map_err(|error| failed(format!("the {name} download failed: {error}")))?
            .error_for_status()
            .map_err(|error| failed(format!("the {name} download failed: {error}")))?;
        std::fs::create_dir_all(dir)
            .map_err(|error| failed(format!("{}: {error}", dir.display())))?;
        let mut temporary = target.clone().into_os_string();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        match std::fs::remove_file(&temporary) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(failed(format!("{}: {error}", temporary.display())));
            }
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| failed(format!("{}: {error}", temporary.display())))?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut stream = response.bytes_stream();
        let mut failure = None;
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    failure = Some(failed(format!("the {name} download failed: {error}")));
                    break;
                }
            };
            written += chunk.len() as u64;
            if written > *size {
                failure = Some(failed(format!("{name} is longer than its {size} bytes")));
                break;
            }
            hasher.update(&chunk);
            if let Err(error) = file.write_all(&chunk) {
                failure = Some(failed(format!("{}: {error}", temporary.display())));
                break;
            }
        }
        let found = digest::written(&hasher.finalize());
        let problem = failure
            .or_else(|| {
                (found != *sha256).then(|| failed(format!("{name} checksum mismatch: {found}")))
            })
            .or_else(|| {
                (written != *size).then(|| failed(format!("{name} is {written} bytes, not {size}")))
            });
        let synced = file
            .sync_all()
            .map_err(|error| failed(format!("{}: {error}", temporary.display())));
        // The handle is closed before the rename, which Windows needs.
        drop(file);
        let checked = problem.map_or_else(
            || {
                synced?;
                std::fs::rename(&temporary, &target)
                    .map_err(|error| failed(format!("{}: {error}", target.display())))?;
                saved = true;
                Ok(())
            },
            Err,
        );
        if let Err(why) = checked {
            let _ = std::fs::remove_file(&temporary);
            return Err(why);
        }
    }
    Ok(if saved {
        format!("saved {}", dir.display())
    } else {
        format!("{} is up to date", dir.display())
    })
}

// ---- The mel spectrogram -------------------------------------------------

/// The mel scale below 1000 Hz is linear, above it logarithmic (librosa's
/// Slaney scale, which Whisper was trained on).
fn hz_to_mel(hz: f32) -> f32 {
    const F_SP: f32 = 200.0 / 3.0;
    const MIN_LOG_HZ: f32 = 1000.0;
    let min_log_mel = MIN_LOG_HZ / F_SP;
    let logstep = 6.4f32.ln() / 27.0;
    if hz >= MIN_LOG_HZ {
        min_log_mel + (hz / MIN_LOG_HZ).ln() / logstep
    } else {
        hz / F_SP
    }
}

fn mel_to_hz(mel: f32) -> f32 {
    const F_SP: f32 = 200.0 / 3.0;
    const MIN_LOG_HZ: f32 = 1000.0;
    let min_log_mel = MIN_LOG_HZ / F_SP;
    let logstep = 6.4f32.ln() / 27.0;
    if mel >= min_log_mel {
        MIN_LOG_HZ * ((mel - min_log_mel) * logstep).exp()
    } else {
        mel * F_SP
    }
}

/// `count` evenly spaced frequencies between `low` and `high` on the mel scale.
fn mel_frequencies(count: usize, low: f32, high: f32) -> Vec<f32> {
    let (low, high) = (hz_to_mel(low), hz_to_mel(high));
    (0..count)
        .map(|i| mel_to_hz(low + (high - low) * i as f32 / (count - 1) as f32))
        .collect()
}

/// The 80 triangular filters over the 201 FFT bins of a 400-sample window,
/// each normalised by its width (librosa's `norm="slaney"`).
fn mel_filters() -> &'static [f32] {
    static FILTERS: OnceLock<Vec<f32>> = OnceLock::new();
    const BINS: usize = whisper::N_FFT / 2 + 1;
    const MEL_BINS: usize = 80;
    FILTERS.get_or_init(|| {
        let frequencies: Vec<f32> = (0..BINS)
            .map(|bin| bin as f32 * (SAMPLE_RATE as f32 / whisper::N_FFT as f32))
            .collect();
        let mel = mel_frequencies(MEL_BINS + 2, 0.0, SAMPLE_RATE as f32 / 2.0);
        let mut filters = vec![0f32; MEL_BINS * BINS];
        for bin in 0..MEL_BINS {
            let lower = mel[bin + 1] - mel[bin];
            let upper = mel[bin + 2] - mel[bin + 1];
            let norm = 2.0 / (mel[bin + 2] - mel[bin]);
            for (at, &hz) in frequencies.iter().enumerate() {
                let down = (hz - mel[bin]) / lower;
                let up = (mel[bin + 2] - hz) / upper;
                filters[bin * BINS + at] = down.min(up).max(0.0) * norm;
            }
        }
        filters
    })
}

/// The Whisper log-mel of up to 30 s of `pcm`: 80 bins by 3000 frames, the
/// audio zero-padded to 30 s and never trimmed, as the model reads it.
fn log_mel(pcm: &[i16]) -> Vec<f32> {
    let mut audio = vec![0f32; whisper::N_SAMPLES];
    for (slot, &sample) in audio.iter_mut().zip(pcm) {
        *slot = f32::from(sample) / 32768.0;
    }
    // torch.stft centres each window with a reflect padding of half of it.
    let pad = whisper::N_FFT / 2;
    let mut padded = Vec::with_capacity(audio.len() + 2 * pad);
    padded.extend((1..=pad).rev().map(|i| audio[i]));
    padded.extend_from_slice(&audio);
    padded.extend((0..pad).map(|i| audio[audio.len() - 2 - i]));
    let window: Vec<f32> = (0..whisper::N_FFT)
        .map(|i| {
            let angle = 2.0 * std::f32::consts::PI * i as f32 / whisper::N_FFT as f32;
            0.5 - 0.5 * angle.cos()
        })
        .collect();
    let filters = mel_filters();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(whisper::N_FFT);
    let mut buffer = vec![Complex32::default(); whisper::N_FFT];
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let bins = whisper::N_FFT / 2 + 1;
    let mut power = vec![0f32; bins];
    let mut mel = vec![0f32; 80 * whisper::N_FRAMES];
    for frame in 0..whisper::N_FRAMES {
        let offset = frame * whisper::HOP_LENGTH;
        for (at, slot) in buffer.iter_mut().enumerate() {
            *slot = Complex32::new(padded[offset + at] * window[at], 0.0);
        }
        fft.process_with_scratch(&mut buffer, &mut scratch);
        for (energy, value) in power.iter_mut().zip(&buffer) {
            *energy = value.norm_sqr();
        }
        for bin in 0..80 {
            let weights = &filters[bin * bins..(bin + 1) * bins];
            let sum: f32 = weights
                .iter()
                .zip(&power)
                .map(|(weight, energy)| weight * energy)
                .sum();
            mel[bin * whisper::N_FRAMES + frame] = sum.max(1e-10).log10();
        }
    }
    let max = mel.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let floor = max - 8.0;
    for value in &mut mel {
        *value = (value.max(floor) + 4.0) / 4.0;
    }
    mel
}

// ---- The tokenizer and the decoder's settings ----------------------------

/// The base code of a language: `pt-BR` and `pt_BR` are `pt`.
fn language_code(language: &str) -> String {
    language
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The token of `language`'s base code, English when Whisper has no such
/// language; `None` when the tokenizer has no language tokens at all.
fn language_token(tokenizer: &Tokenizer, language: &str) -> Option<u32> {
    let code = language_code(language);
    tokenizer
        .token_to_id(&format!("<|{code}|>"))
        .or_else(|| tokenizer.token_to_id("<|en|>"))
}

/// Every language token the tokenizer has, by id: `<|xx|>` with two lowercase
/// letters.
fn language_candidates(tokenizer: &Tokenizer) -> Vec<u32> {
    let mut ids: Vec<u32> = tokenizer
        .get_added_tokens_decoder()
        .into_iter()
        .filter(|(_, token)| {
            token
                .content
                .strip_prefix("<|")
                .and_then(|rest| rest.strip_suffix("|>"))
                .is_some_and(|code| code.len() == 2 && code.chars().all(|c| c.is_ascii_lowercase()))
        })
        .map(|(id, _)| id)
        .collect();
    ids.sort_unstable();
    ids
}

/// The vocabulary as prompt tokens: the terms comma-separated after a leading
/// space, as the text before the answer reads, or none when it does not fit
/// `room` tokens: a long glossary never fails a transcription.
fn prompt_tokens(tokenizer: &Tokenizer, vocabulary: &[String], room: usize) -> Vec<u32> {
    if vocabulary.is_empty() {
        return Vec::new();
    }
    let text = format!(" {}", vocabulary.join(", "));
    let Ok(encoded) = tokenizer.encode(text.as_str(), false) else {
        return Vec::new();
    };
    let ids = encoded.get_ids();
    if ids.len() > room {
        return Vec::new();
    }
    ids.to_vec()
}

/// The token said next: the likeliest one not suppressed.
fn pick(logits: &[f32], suppressed: &HashSet<u32>) -> Option<u32> {
    logits
        .iter()
        .enumerate()
        .filter(|(id, _)| !suppressed.contains(&(*id as u32)))
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(id, _)| id as u32)
}

/// How likely the clip has no speech at all, from the first step's logits.
fn no_speech_probability(logits: &[f32], no_speech: u32) -> f64 {
    let Some(&own) = logits.get(no_speech as usize) else {
        return 0.0;
    };
    let max = f64::from(logits.iter().copied().fold(f32::NEG_INFINITY, f32::max));
    let total: f64 = logits
        .iter()
        .map(|&logit| (f64::from(logit) - max).exp())
        .sum();
    (f64::from(own) - max).exp() / total
}

/// Whether the tokens just said end in a loop: a tail repeating with a short
/// period, as a decoder stuck on "thank you" does.
fn looping(tokens: &[u32]) -> bool {
    let tail = &tokens[tokens.len().saturating_sub(32)..];
    (1..=8).any(|period| {
        tail.len() > period * 3 && tail[period..].iter().zip(tail).all(|(a, b)| a == b)
    })
}

/// How a local model hears: the language, or detection, and everything the
/// decoder is given and never says.
struct Settings {
    tokenizer: Tokenizer,
    language: Language,
    /// Every language token, for detection.
    languages: Vec<u32>,
    /// `<|startoftranscript|>`.
    start: u32,
    /// `<|endoftext|>`, which ends a transcript.
    end: u32,
    /// `<|nospeech|>`, when the tokenizer names it.
    no_speech: Option<u32>,
    /// The tokens after the language: `<|transcribe|>`, `<|notimestamps|>` and
    /// the vocabulary's prompt.
    prefix: Vec<u32>,
    /// What the decoder never says: the provider's suppressed tokens, every
    /// special token but the end, and the timestamps.
    suppressed: HashSet<u32>,
    /// The most tokens one 30 s window may say.
    max_tokens: usize,
}

/// The language a clip is heard in.
enum Language {
    /// One token, `<|en|>`.
    Fixed(u32),
    /// Heard from `<|startoftranscript|>`, the likeliest language token.
    Detect,
}

/// What the decoder answers, over the encoder's audio.
trait Engine {
    /// The logits after `tokens`: the whole prompt when `start`, else one token
    /// more, the decoder keeping what it read.
    fn logits(&mut self, tokens: &[u32], start: bool) -> Result<Vec<f32>, TranscriptionError>;

    /// The language token heard at `start`.
    fn detect(&mut self, start: u32, candidates: &[u32]) -> Result<u32, TranscriptionError> {
        let logits = self.logits(&[start], true)?;
        candidates
            .iter()
            .filter_map(|&candidate| {
                logits
                    .get(candidate as usize)
                    .map(|score| (candidate, score))
            })
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(candidate, _)| candidate)
            .ok_or_else(|| failed("the whisper tokenizer knows no language"))
    }
}

/// The candle decoder, over one clip's encoded audio.
struct CandleEngine<'a> {
    whisper: &'a mut Whisper,
    audio: &'a Tensor,
}

impl Engine for CandleEngine<'_> {
    fn logits(&mut self, tokens: &[u32], start: bool) -> Result<Vec<f32>, TranscriptionError> {
        let input = Tensor::new(tokens, &Device::Cpu)
            .map_err(stopped)?
            .unsqueeze(0)
            .map_err(stopped)?;
        let hidden = self
            .whisper
            .decoder
            .forward(&input, self.audio, start)
            .map_err(stopped)?;
        let last = hidden.dim(1).map_err(stopped)? - 1;
        let logits = self
            .whisper
            .decoder
            .final_linear(&hidden)
            .map_err(stopped)?
            .i((0, last))
            .map_err(stopped)?;
        logits.to_vec1::<f32>().map_err(stopped)
    }
}

/// What the decoder hears with `settings`, from the prompt it is given to the
/// end of the text: the greedy answer, with the no-speech and loop safeguards.
fn hear(engine: &mut dyn Engine, settings: &Settings) -> Result<String, TranscriptionError> {
    let language = match settings.language {
        Language::Fixed(token) => token,
        Language::Detect => engine.detect(settings.start, &settings.languages)?,
    };
    let mut prompt = vec![settings.start, language];
    prompt.extend_from_slice(&settings.prefix);
    let mut logits = engine.logits(&prompt, true)?;
    let mut said = Vec::new();
    let mut first = true;
    while said.len() < settings.max_tokens {
        if first {
            first = false;
            if let Some(no_speech) = settings.no_speech
                && no_speech_probability(&logits, no_speech) > whisper::NO_SPEECH_THRESHOLD
            {
                return Ok(String::new());
            }
        }
        let Some(next) = pick(&logits, &settings.suppressed) else {
            break;
        };
        if next == settings.end {
            break;
        }
        said.push(next);
        if looping(&said) {
            break;
        }
        logits = engine.logits(&[next], false)?;
    }
    settings.tokenizer.decode(&said, true).map_err(|error| {
        failed(format!(
            "the local transcription could not be read: {error}"
        ))
    })
}

// ---- The transcriber -----------------------------------------------------

/// The whisper-base model and what it hears in each clip.
pub struct LocalWhisper {
    inner: Arc<Inner>,
}

struct Inner {
    /// The decoder keeps what it read between tokens, so one clip runs at a time.
    model: Mutex<Whisper>,
    settings: Settings,
}

impl Inner {
    /// What is said in one 30 s window of `pcm`.
    fn window(&self, pcm: &[i16]) -> Result<String, TranscriptionError> {
        let mut model = self.model.lock().map_err(|_| {
            failed("the local transcription is unavailable after an earlier failure")
        })?;
        let mel = Tensor::from_vec(log_mel(pcm), (1, 80, whisper::N_FRAMES), &Device::Cpu)
            .map_err(stopped)?;
        let audio = model.encoder.forward(&mel, false).map_err(stopped)?;
        let mut engine = CandleEngine {
            whisper: &mut model,
            audio: &audio,
        };
        hear(&mut engine, &self.settings)
    }

    fn transcribe(&self, pcm: &[i16]) -> Result<Vec<Phrase>, TranscriptionError> {
        windows(pcm, |part| self.window(part))
    }
}

/// Each 30 s window of `pcm`, heard in turn: one phrase per window that says
/// something, timed from the clip's start.
fn windows(
    pcm: &[i16],
    mut hear: impl FnMut(&[i16]) -> Result<String, TranscriptionError>,
) -> Result<Vec<Phrase>, TranscriptionError> {
    if is_silent(pcm) {
        return Ok(Vec::new());
    }
    let mut phrases = Vec::new();
    for (index, part) in pcm.chunks(whisper::N_SAMPLES).enumerate() {
        let text = hear(part)?.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let start = (index * whisper::N_SAMPLES) as f64 / f64::from(SAMPLE_RATE);
        phrases.push(Phrase {
            start,
            end: start + part.len() as f64 / f64::from(SAMPLE_RATE),
            text,
            words: Vec::new(),
        });
    }
    Ok(phrases)
}

/// Whether there is nothing to hear: no samples, or only zeros.
fn is_silent(pcm: &[i16]) -> bool {
    pcm.iter().all(|&sample| sample == 0)
}

impl LocalWhisper {
    /// Load `model` from `dir`, hearing `language` (a code or "auto"), biased
    /// toward `vocabulary`. The bundle must be there: a local model never
    /// downloads while a session runs.
    pub fn load(
        dir: &Path,
        model: &str,
        language: &str,
        vocabulary: &[String],
    ) -> Result<Self, TranscriptionError> {
        if !MODELS.contains(&model) {
            return Err(failed(format!("unknown local transcription model {model}")));
        }
        let missing: Vec<&str> = BUNDLE_FILES
            .iter()
            .filter(|(name, _, _)| !dir.join(name).is_file())
            .map(|(name, _, _)| *name)
            .collect();
        if !missing.is_empty() {
            return Err(failed(format!(
                "{model} is not installed in {} (missing {}); run `eco setup`",
                dir.display(),
                missing.join(", ")
            )));
        }
        let read = |name: &str| {
            std::fs::read(dir.join(name))
                .map_err(|error| failed(format!("{}: {error}", dir.join(name).display())))
        };
        let text = String::from_utf8_lossy(&read(CONFIG_FILE)?).into_owned();
        let mut value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| failed(format!("{CONFIG_FILE}: {error}")))?;
        // An older export may write the suppression as null; the default is none.
        if value
            .get("suppress_tokens")
            .is_some_and(serde_json::Value::is_null)
        {
            value
                .as_object_mut()
                .expect("the whisper config is an object")
                .remove("suppress_tokens");
        }
        let config: WhisperConfig = serde_json::from_value(value)
            .map_err(|error| failed(format!("{CONFIG_FILE}: {error}")))?;
        let tokenizer = Tokenizer::from_file(dir.join(TOKENIZER_FILE))
            .map_err(|error| failed(format!("{}: {error}", dir.join(TOKENIZER_FILE).display())))?;
        let special = |name: &str| {
            tokenizer
                .token_to_id(name)
                .ok_or_else(|| failed(format!("the whisper tokenizer has no {name}")))
        };
        let start = special("<|startoftranscript|>")?;
        let end = special("<|endoftext|>")?;
        let transcribe = special("<|transcribe|>")?;
        let no_timestamps = special("<|notimestamps|>")?;
        let language = match language {
            "auto" => Language::Detect,
            code => Language::Fixed(
                language_token(&tokenizer, code)
                    .ok_or_else(|| failed("the whisper tokenizer has no language tokens"))?,
            ),
        };
        let mut suppressed: HashSet<u32> = config.suppress_tokens.iter().copied().collect();
        for (id, token) in tokenizer.get_added_tokens_decoder() {
            if token.special && id != end {
                suppressed.insert(id);
            }
        }
        let no_speech = ["<|nospeech|>", "<|nocaptions|>"]
            .into_iter()
            .find_map(|name| tokenizer.token_to_id(name));
        let languages = language_candidates(&tokenizer);
        let room = config.max_target_positions / 2;
        let mut prefix = vec![transcribe, no_timestamps];
        prefix.extend(prompt_tokens(&tokenizer, vocabulary, room));
        let max_tokens = config
            .max_target_positions
            .saturating_sub(2 + prefix.len())
            .max(1);
        let settings = Settings {
            tokenizer,
            language,
            languages,
            start,
            end,
            no_speech,
            prefix,
            suppressed,
            max_tokens,
        };
        let weights = read(MODEL_FILE)?;
        let builder = VarBuilder::from_buffered_safetensors(weights, DType::F32, &Device::Cpu)
            .map_err(stopped)?;
        let model = Whisper::load(&builder, config).map_err(stopped)?;
        Ok(Self {
            inner: Arc::new(Inner {
                model: Mutex::new(model),
                settings,
            }),
        })
    }
}

impl SpeechToText for LocalWhisper {
    fn transcribe<'a>(
        &'a self,
        pcm: &'a [i16],
    ) -> BoxFuture<'a, Result<Transcript, TranscriptionError>> {
        Box::pin(async move {
            let inner = Arc::clone(&self.inner);
            let pcm = pcm.to_vec();
            let phrases = tokio::task::spawn_blocking(move || inner.transcribe(&pcm))
                .await
                .map_err(|error| failed(format!("the local transcription stopped: {error}")))??;
            Ok(Transcript {
                phrases,
                request: None,
            })
        })
    }
}

#[cfg(test)]
mod tests;
