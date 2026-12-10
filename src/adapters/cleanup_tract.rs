//! The on-device cleanup tagger through tract: a byte-level BPE tokenizer, the
//! tagger run over overlapping windows of whole atoms, and the decoder that
//! turns its logits into a cleaned line. The model bundle is downloaded on
//! demand and checked by checksum.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;
use unicode_normalization::UnicodeNormalization;

use crate::domain::cleanup_crf::{
    ACTION_STATES, Atoms, CASE_CLASSES, CleanupRuntime, Crf, Decode, HeadLogits, PUNCT_CLASSES,
    PUNCT_DIM, PairReadout,
};
use crate::domain::cleanup_safety::{self, CleanupDecision};
use crate::ports::{CleanupError, TranscriptCleaner};

/// The tagger's ONNX export.
pub const MODEL_FILE: &str = "cleanup_tagger_v3.int8.onnx";
/// The decoder's weights and thresholds.
pub const RUNTIME_FILE: &str = "runtime.json";
/// The tagger's tokenizer.
pub const TOKENIZER_FILE: &str = "tokenizer.json";

/// The release of CleanupTaggerV3.1 for ONNX runtimes, Apache-2.0, built on the
/// `jhu-clsp/ettin-encoder-32m` backbone.
pub const BUNDLE_URL: &str = "https://github.com/anomalyco/hex/releases/download/model-cleanup-tagger-3/HexCleanupTagger-3-onnx.zip";
/// The archive's SHA-256, as the release names it.
pub const BUNDLE_SHA256: &str = "e8e468e3e36b45a0c62f6aab136a49ecb0de451e43690f02bffe5303140c42ce";
/// The files the archive holds and each one's SHA-256.
pub const BUNDLE_FILES: [(&str, &str); 3] = [
    (
        MODEL_FILE,
        "432c7dcecd4e28af0f6a54af746636ba760f087ccdd08b239cd8485c68e927b7",
    ),
    (
        RUNTIME_FILE,
        "257880bae3920c19d96a77b5e81ed3024762b5f26c0d88775b7bc529e80b4d3c",
    ),
    (
        TOKENIZER_FILE,
        "688b8465db1b50e35d32988347ece2923244b57f4f00db0dffde1b51940ffcbe",
    ),
];

/// The longest window tract runs: the export is analysed per concrete length.
const MAX_TOKENS: usize = 256;
/// Atoms two neighbouring windows share.
const WINDOW_OVERLAP: usize = 16;
/// The concrete lengths a plan is compiled for, smallest first.
const BUCKETS: [usize; 4] = [32, 64, 128, 256];
/// The most of one archived file that is read, so a bad archive cannot fill memory.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn failed(why: impl Into<String>) -> CleanupError {
    CleanupError(why.into())
}

impl From<TractError> for CleanupError {
    fn from(error: TractError) -> Self {
        Self(format!("{error:#}"))
    }
}

/// Whether the English-only tagger should run on a line in `language`: it does
/// when the language is unknown, "auto", or English.
pub fn english(language: &str) -> bool {
    language.is_empty() || language == "auto" || language.starts_with("en")
}

// ---- The tokenizer -------------------------------------------------------

#[derive(Deserialize)]
struct TokenizerFile {
    #[serde(default)]
    added_tokens: Vec<AddedToken>,
    normalizer: Option<Typed>,
    pre_tokenizer: Option<PreTokenizer>,
    model: BpeModel,
}

#[derive(Deserialize)]
struct AddedToken {
    id: u32,
    content: String,
}

#[derive(Deserialize)]
struct Typed {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct PreTokenizer {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    add_prefix_space: bool,
    #[serde(default = "yes")]
    use_regex: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct BpeModel {
    #[serde(rename = "type")]
    kind: String,
    vocab: HashMap<String, u32>,
    merges: Vec<Merge>,
}

/// Newer files write a merge as a pair, older ones as "a b".
#[derive(Deserialize)]
#[serde(untagged)]
enum Merge {
    Pair([String; 2]),
    Joined(String),
}

/// The model's tokenizer: byte-level BPE as Hugging Face's `tokenizer.json`
/// writes it, with no tokenizer crate.
struct Bpe {
    /// Each mergeable pair of ids: its rank, and the id it merges into.
    merges: HashMap<(u32, u32), (u32, u32)>,
    /// The id of each byte's byte-level character.
    bytes: [Option<u32>; 256],
    /// Added tokens a word may hold, longest first.
    added: Vec<(String, u32)>,
    cls: u32,
    sep: u32,
    /// What pads a window to a compiled length; its mask is zero there.
    pad: i64,
}

/// GPT-2's map from bytes to printable characters.
fn byte_chars() -> [char; 256] {
    let mut chars = ['\0'; 256];
    let mut next = 256_u32;
    for byte in 0..=255_u8 {
        let printable = matches!(byte, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
        chars[usize::from(byte)] = if printable {
            char::from(byte)
        } else {
            let ch = char::from_u32(next).expect("a printable stand-in");
            next += 1;
            ch
        };
    }
    chars
}

impl Bpe {
    fn from_json(json: &str) -> Result<Self, CleanupError> {
        let file: TokenizerFile = serde_json::from_str(json)
            .map_err(|error| failed(format!("the cleanup tokenizer is unreadable: {error}")))?;
        let unsupported = |what: &str| {
            Err(failed(format!(
                "the cleanup tokenizer's {what} is not supported"
            )))
        };
        if file.model.kind != "BPE" {
            return unsupported("model");
        }
        if file.normalizer.as_ref().is_some_and(|it| it.kind != "NFC") {
            return unsupported("normalizer");
        }
        match &file.pre_tokenizer {
            Some(pre) if pre.kind == "ByteLevel" && !pre.add_prefix_space && pre.use_regex => {}
            _ => return unsupported("pre-tokenizer"),
        }
        let vocab = file.model.vocab;
        let chars = byte_chars();
        let mut bytes = [None; 256];
        for (byte, ch) in chars.iter().enumerate() {
            bytes[byte] = vocab.get(&ch.to_string()).copied();
        }
        if !(0..0x80).all(|byte| bytes[byte].is_some()) {
            return Err(failed("the cleanup tokenizer is missing a byte"));
        }
        let mut merges = HashMap::with_capacity(file.model.merges.len());
        for (rank, merge) in file.model.merges.into_iter().enumerate() {
            let (left, right) = match merge {
                Merge::Pair([left, right]) => (left, right),
                Merge::Joined(joined) => match joined.split_once(' ') {
                    Some((left, right)) => (left.to_owned(), right.to_owned()),
                    None => continue,
                },
            };
            let merged = format!("{left}{right}");
            if let (Some(&left), Some(&right), Some(&merged)) =
                (vocab.get(&left), vocab.get(&right), vocab.get(&merged))
            {
                merges.entry((left, right)).or_insert((rank as u32, merged));
            }
        }
        let special = |name: &str| {
            file.added_tokens
                .iter()
                .find(|token| token.content == name)
                .map(|token| token.id)
                .ok_or_else(|| failed(format!("the cleanup tokenizer has no {name}")))
        };
        let (cls, sep) = (special("[CLS]")?, special("[SEP]")?);
        let pad = i64::from(
            file.added_tokens
                .iter()
                .find(|token| token.content == "[PAD]")
                .map_or(0, |token| token.id),
        );
        let mut added: Vec<(String, u32)> = file
            .added_tokens
            .iter()
            .filter(|token| !token.content.trim().is_empty())
            .map(|token| (token.content.clone(), token.id))
            .collect();
        added.sort_by_key(|(content, _)| std::cmp::Reverse(content.len()));
        Ok(Self {
            merges,
            bytes,
            added,
            cls,
            sep,
            pad,
        })
    }

    /// One word's ids.
    fn word(&self, word: &str) -> Vec<u32> {
        let word: String = word.nfc().collect();
        let mut ids = Vec::new();
        let mut rest = word.as_str();
        while !rest.is_empty() {
            // The leftmost added token, the longest where two start together.
            let found = self
                .added
                .iter()
                .filter_map(|(content, id)| {
                    rest.find(content.as_str()).map(|at| (at, content, *id))
                })
                .min_by_key(|(at, content, _)| (*at, std::cmp::Reverse(content.len())));
            let Some((at, content, id)) = found else {
                self.text(rest, &mut ids);
                break;
            };
            self.text(&rest[..at], &mut ids);
            ids.push(id);
            rest = &rest[at + content.len()..];
        }
        ids
    }

    fn text(&self, text: &str, ids: &mut Vec<u32>) {
        for piece in pieces(text) {
            self.piece(piece, ids);
        }
    }

    /// Merges a piece's byte-level characters, the lowest rank first and the
    /// leftmost of equal ranks, as Hugging Face's BPE does.
    fn piece(&self, piece: &str, ids: &mut Vec<u32>) {
        let mut symbols: Vec<u32> = piece
            .bytes()
            .filter_map(|byte| self.bytes[usize::from(byte)])
            .collect();
        loop {
            let best = symbols
                .windows(2)
                .enumerate()
                .filter_map(|(at, pair)| {
                    self.merges
                        .get(&(pair[0], pair[1]))
                        .map(|&(rank, merged)| (rank, at, merged))
                })
                .min();
            let Some((_, at, merged)) = best else { break };
            symbols[at] = merged;
            symbols.remove(at + 1);
        }
        ids.extend(symbols);
    }

    fn prefix_id(&self, token: &str) -> Result<i32, CleanupError> {
        self.added
            .iter()
            .find(|(name, _)| name == token)
            .and_then(|(_, id)| i32::try_from(*id).ok())
            .ok_or_else(|| failed(format!("the cleanup tokenizer lacks the token {token}")))
    }

    /// The windows of whole words that cover `words`, each with [CLS], the
    /// prefix and [SEP], at most `max_tokens` long, sharing `overlap` atoms.
    fn overlapping(
        &self,
        words: &[String],
        max_tokens: usize,
        prefix: &[i32],
        overlap: usize,
    ) -> Vec<Window> {
        let room = max_tokens.saturating_sub(2 + prefix.len()).max(1);
        let encoded: Vec<Vec<u32>> = words
            .iter()
            .map(|word| {
                let mut ids = self.word(word);
                ids.truncate(room);
                ids
            })
            .collect();
        let mut windows = Vec::new();
        let mut start = 0;
        while start < words.len() {
            let mut ids = vec![self.cls as i32];
            ids.extend_from_slice(prefix);
            let mut first = Vec::new();
            let mut end = start;
            let mut used = 0;
            while end < words.len() && used + encoded[end].len() <= room {
                first.push(ids.len());
                ids.extend(encoded[end].iter().map(|&id| id as i32));
                used += encoded[end].len();
                end += 1;
            }
            ids.push(self.sep as i32);
            windows.push(Window {
                words: start..end,
                input_ids: ids,
                first,
            });
            if end == words.len() {
                break;
            }
            start = end
                .saturating_sub(overlap.min((end - start).saturating_sub(1)))
                .max(start + 1);
        }
        windows
    }
}

/// One model run's worth of words: their ids between [CLS], the prefix and
/// [SEP], and where each word's first sub-token is.
struct Window {
    words: std::ops::Range<usize>,
    input_ids: Vec<i32>,
    first: Vec<usize>,
}

/// A class the GPT-2 pre-tokenizer tells apart.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Letter,
    Number,
    Other,
}

fn class_of(ch: char) -> Option<Class> {
    if ch.is_alphabetic() {
        Some(Class::Letter)
    } else if ch.is_numeric() {
        Some(Class::Number)
    } else if ch.is_whitespace() {
        None
    } else {
        Some(Class::Other)
    }
}

/// GPT-2's pre-tokenizer pieces of one word: contractions first, then an
/// optional ASCII space with a run of letters, numbers or other marks, then
/// whitespace.
fn pieces(text: &str) -> Vec<&str> {
    const CONTRACTIONS: [&str; 7] = ["'s", "'t", "'re", "'ve", "'m", "'ll", "'d"];
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if let Some(contraction) = CONTRACTIONS.iter().find(|c| rest.starts_with(**c)) {
            found.push(&rest[..contraction.len()]);
            at += contraction.len();
            continue;
        }
        let space = usize::from(rest.starts_with(' '));
        let body = &rest[space..];
        match body.chars().next().and_then(class_of) {
            Some(class) => {
                let run: usize = body
                    .chars()
                    .take_while(|&ch| class_of(ch) == Some(class))
                    .map(char::len_utf8)
                    .sum();
                found.push(&text[at..at + space + run]);
                at += space + run;
            }
            None => {
                let run: usize = rest
                    .chars()
                    .take_while(|ch| ch.is_whitespace())
                    .map(char::len_utf8)
                    .sum();
                let run = run.max(1);
                found.push(&text[at..at + run]);
                at += run;
            }
        }
    }
    found
}

// ---- The runtime file ----------------------------------------------------

#[derive(Deserialize)]
struct RuntimeFile {
    schema_version: u32,
    max_seq_len: usize,
    action_crf: CrfFile,
    punct_pair: PairFile,
    #[serde(default)]
    prefix_tokens: bool,
    #[serde(default)]
    decode: DecodeFile,
    schema: SchemaFile,
}

#[derive(Deserialize)]
struct CrfFile {
    start: Vec<f64>,
    end: Vec<f64>,
    trans: Vec<Vec<f64>>,
}

#[derive(Deserialize)]
struct PairFile {
    weight: Vec<Vec<f32>>,
    bias: Vec<f32>,
}

#[derive(Deserialize)]
struct SchemaFile {
    heads: HashMap<String, Vec<String>>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(default)]
struct DecodeFile {
    keep_bias: f64,
    min_span_prob: f64,
    min_punct_edit_prob: f64,
    min_nonseam_punct_edit_prob: f64,
    min_case_edit_prob: f64,
    delete_openers: bool,
}

impl Default for DecodeFile {
    fn default() -> Self {
        let decode = Decode::default();
        Self {
            keep_bias: decode.keep_bias,
            min_span_prob: decode.min_span_prob,
            min_punct_edit_prob: decode.min_punct_edit_prob,
            min_nonseam_punct_edit_prob: decode.min_nonseam_punct_edit_prob,
            min_case_edit_prob: decode.min_case_edit_prob,
            delete_openers: decode.delete_openers,
        }
    }
}

impl DecodeFile {
    fn decode(self) -> Result<Decode, CleanupError> {
        for (name, value) in [
            ("min_span_prob", self.min_span_prob),
            ("min_punct_edit_prob", self.min_punct_edit_prob),
            (
                "min_nonseam_punct_edit_prob",
                self.min_nonseam_punct_edit_prob,
            ),
            ("min_case_edit_prob", self.min_case_edit_prob),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(failed(format!("the cleanup {name} must be a probability")));
            }
        }
        if !self.keep_bias.is_finite() {
            return Err(failed("the cleanup keep_bias must be finite"));
        }
        Ok(Decode {
            keep_bias: self.keep_bias,
            min_span_prob: self.min_span_prob,
            min_punct_edit_prob: self.min_punct_edit_prob,
            min_nonseam_punct_edit_prob: self.min_nonseam_punct_edit_prob,
            min_case_edit_prob: self.min_case_edit_prob,
            delete_openers: self.delete_openers,
        })
    }
}

const ACTION_NAMES: [&str; ACTION_STATES] = [
    "KEEP",
    "B_OPENER",
    "I_OPENER",
    "S_FILLER",
    "B_FILLER",
    "I_FILLER",
    "E_FILLER",
    "S_RESTART",
    "B_RESTART",
    "I_RESTART",
    "E_RESTART",
    "B_REPARANDUM",
    "I_REPARANDUM",
    "B_CUE",
    "I_CUE",
];
const PUNCT_NAMES: [&str; PUNCT_CLASSES] = [
    "KEEP_RAW",
    "STRIP_PUNCT",
    "SET_COMMA",
    "SET_PERIOD",
    "SET_QUESTION",
    "SET_EXCLAMATION",
    "SET_COLON",
    "SET_NEWLINE",
    "SET_BULLET",
];
const CASE_NAMES: [&str; CASE_CLASSES] = ["KEEP_RAW", "CAP_FIRST", "LOWER_FIRST", "ALL_CAPS"];
const SPAN_NAMES: [&str; 11] = [
    "O", "B_NUMBER", "I_NUMBER", "B_EMAIL", "I_EMAIL", "B_URL", "I_URL", "B_CODE", "I_CODE",
    "B_UNIT", "I_UNIT",
];

impl RuntimeFile {
    fn parse(json: &str) -> Result<(CleanupRuntime, usize, bool), CleanupError> {
        let file: Self = serde_json::from_str(json)
            .map_err(|error| failed(format!("the cleanup runtime is unreadable: {error}")))?;
        if file.schema_version != 3 || !(5..=512).contains(&file.max_seq_len) {
            return Err(failed(
                "the cleanup runtime needs schema_version 3 and max_seq_len 5..512",
            ));
        }
        let action = Crf::<ACTION_STATES>::new(
            &file.action_crf.start,
            &file.action_crf.end,
            &file.action_crf.trans,
        )
        .map_err(failed)?;
        let pair =
            PairReadout::new(&file.punct_pair.weight, &file.punct_pair.bias).map_err(failed)?;
        let decode = file.decode.decode()?;
        for (name, labels) in [
            ("action", ACTION_NAMES.as_slice()),
            ("punct_edit", PUNCT_NAMES.as_slice()),
            ("case_edit", CASE_NAMES.as_slice()),
            ("span", SPAN_NAMES.as_slice()),
        ] {
            if !file
                .schema
                .heads
                .get(name)
                .is_some_and(|found| found.iter().map(String::as_str).eq(labels.iter().copied()))
            {
                return Err(failed(format!(
                    "the cleanup {name} labels do not match the decoder"
                )));
            }
        }
        Ok((
            CleanupRuntime {
                action,
                pair,
                decode,
            },
            file.max_seq_len,
            file.prefix_tokens,
        ))
    }
}

// ---- Running the tagger ---------------------------------------------------

/// The model's heads for one window, flattened row by row: actions, left
/// punctuation projections, right ones and case.
trait Runner: Send + Sync {
    fn run(&self, ids: &[i32]) -> Result<Vec<Vec<f32>>, CleanupError>;
}

/// The tract plan of one window length, compiled once and kept.
struct TractRunner {
    base: InferenceModel,
    plans: Mutex<HashMap<usize, Arc<TypedRunnableModel>>>,
    pad: i64,
}

/// The smallest compiled length that holds `tokens`.
fn bucket_for(tokens: usize) -> Option<usize> {
    BUCKETS.into_iter().find(|&bucket| tokens <= bucket)
}

impl TractRunner {
    fn plan(&self, bucket: usize) -> Result<Arc<TypedRunnableModel>, CleanupError> {
        let mut plans = self.plans.lock().expect("not poisoned");
        if let Some(plan) = plans.get(&bucket) {
            return Ok(Arc::clone(plan));
        }
        let mut model = self.base.clone();
        model.set_input_fact(0, i64::fact([1, bucket]).into())?;
        model.set_input_fact(1, i64::fact([1, bucket]).into())?;
        let plan = model.into_optimized()?.into_runnable()?;
        plans.insert(bucket, Arc::clone(&plan));
        Ok(plan)
    }
}

impl Runner for TractRunner {
    fn run(&self, ids: &[i32]) -> Result<Vec<Vec<f32>>, CleanupError> {
        let bucket = bucket_for(ids.len())
            .ok_or_else(|| failed("the cleanup window is longer than any compiled plan"))?;
        let plan = self.plan(bucket)?;
        let mut input = vec![self.pad; bucket];
        for (slot, &id) in input.iter_mut().zip(ids) {
            *slot = i64::from(id);
        }
        let mut mask = vec![0i64; bucket];
        mask[..ids.len()].fill(1);
        let input = Tensor::from_shape(&[1, bucket], &input)?;
        let attention = Tensor::from_shape(&[1, bucket], &mask)?;
        let outputs = plan.run(tvec!(input.into(), attention.into()))?;
        let widths = [ACTION_STATES, PUNCT_DIM, PUNCT_DIM, CASE_CLASSES];
        let mut heads = Vec::with_capacity(widths.len());
        for (index, width) in widths.into_iter().enumerate() {
            let data = outputs[index].try_as_plain_ram()?.as_slice::<f32>()?;
            if data.len() != bucket * width {
                return Err(failed(format!(
                    "the cleanup output {index} is not {bucket} rows of {width}"
                )));
            }
            heads.push(data.to_vec());
        }
        Ok(heads)
    }
}

/// What turns a line into the tagger's per-atom logits.
trait Scorer: Send + Sync {
    fn score(&self, words: &[String]) -> Result<Vec<HeadLogits>, CleanupError>;
}

/// The BPE tokenizer and the tagger behind it.
struct TractScorer {
    bpe: Bpe,
    prefix: Vec<i32>,
    max_tokens: usize,
    runner: Arc<dyn Runner>,
}

/// One atom's heads from a window's flat rows.
fn row<const N: usize>(head: &[f32], at: usize) -> [f32; N] {
    std::array::from_fn(|j| head[at * N + j])
}

fn row_logits(heads: &[Vec<f32>], at: usize) -> HeadLogits {
    HeadLogits {
        action: row(&heads[0], at),
        left: row(&heads[1], at),
        right: row(&heads[2], at),
        case: row(&heads[3], at),
    }
}

/// Stitch each atom's logits from the window that saw it furthest from an edge.
fn stitch(
    words: usize,
    windows: Vec<Window>,
    mut run: impl FnMut(&[i32]) -> Result<Vec<Vec<f32>>, CleanupError>,
) -> Result<Vec<HeadLogits>, CleanupError> {
    let mut logits = vec![HeadLogits::default(); words];
    let mut margins = vec![0usize; words];
    for window in windows {
        if window.first.is_empty() {
            return Err(failed("a cleanup window holds no atom"));
        }
        let heads = run(&window.input_ids)?;
        let widths = [ACTION_STATES, PUNCT_DIM, PUNCT_DIM, CASE_CLASSES];
        let rows = heads
            .first()
            .map(|head| head.len() / ACTION_STATES)
            .unwrap_or(0);
        if heads.len() != widths.len()
            || rows < window.input_ids.len()
            || heads
                .iter()
                .zip(widths)
                .any(|(head, width)| head.len() != rows * width)
            || heads.iter().flatten().any(|value| !value.is_finite())
        {
            return Err(failed("the cleanup heads do not match their window"));
        }
        for (local, &at) in window.first.iter().enumerate() {
            let i = window.words.start + local;
            let margin = local.min(window.first.len() - 1 - local) + 1;
            if margin > margins[i] {
                logits[i] = row_logits(&heads, at);
                margins[i] = margin;
            }
        }
    }
    if margins.contains(&0) {
        return Err(failed("the cleanup left an atom without a score"));
    }
    Ok(logits)
}

impl Scorer for TractScorer {
    fn score(&self, words: &[String]) -> Result<Vec<HeadLogits>, CleanupError> {
        let windows = self
            .bpe
            .overlapping(words, self.max_tokens, &self.prefix, WINDOW_OVERLAP);
        stitch(words.len(), windows, |ids| self.runner.run(ids))
    }
}

// ---- The cleaner ---------------------------------------------------------

/// A transcript cleaner that runs the on-device tagger: English only, off the
/// async runtime, within `timeout`, and never failing a line: a line it cannot
/// clean is kept as it was.
pub struct TractTranscriptCleaner {
    inner: Arc<Inner>,
    timeout: Duration,
}

struct Inner {
    scorer: Arc<dyn Scorer>,
    runtime: CleanupRuntime,
}

impl Inner {
    fn clean(&self, text: &str, protected: &[String]) -> Result<String, CleanupError> {
        let atoms = Atoms::new(text);
        if atoms.items.is_empty() {
            return Ok(text.to_owned());
        }
        let words = atoms.model_words();
        let logits = self.scorer.score(&words)?;
        if logits.len() != atoms.items.len() {
            return Err(failed("the cleanup scored another number of atoms"));
        }
        let rendered = self.runtime.decode(&atoms, &logits, protected);
        accept(text, &rendered, protected)
    }
}

/// The rendition, if the permanent vetoes accept it.
fn accept(raw: &str, rendered: &str, protected: &[String]) -> Result<String, CleanupError> {
    match cleanup_safety::verify(raw, rendered, protected) {
        CleanupDecision::Accept(cleaned) => Ok(cleaned),
        CleanupDecision::Veto(reason) => Err(failed(reason.to_string())),
    }
}

impl TractTranscriptCleaner {
    /// Load the bundle in `dir`, compiling no plan yet: each window length is
    /// compiled the first time a line needs it.
    pub fn load(dir: &Path, timeout: Duration) -> Result<Self, CleanupError> {
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name))
                .map_err(|error| failed(format!("{}: {error}", dir.join(name).display())))
        };
        let (runtime, max_seq_len, prefix_tokens) = RuntimeFile::parse(&read(RUNTIME_FILE)?)?;
        let bpe = Bpe::from_json(&read(TOKENIZER_FILE)?)?;
        let prefix = if prefix_tokens {
            vec![
                bpe.prefix_id("<asr:qwen3>")?,
                bpe.prefix_id("<style:prose>")?,
            ]
        } else {
            Vec::new()
        };
        let base = tract_onnx::onnx()
            .with_ignore_value_info(true)
            .model_for_path(dir.join(MODEL_FILE))?;
        let runner = Arc::new(TractRunner {
            base,
            plans: Mutex::new(HashMap::new()),
            pad: bpe.pad,
        });
        let scorer = Arc::new(TractScorer {
            bpe,
            prefix,
            max_tokens: max_seq_len.min(MAX_TOKENS),
            runner,
        });
        Ok(Self {
            inner: Arc::new(Inner { scorer, runtime }),
            timeout,
        })
    }

    #[cfg(test)]
    fn with_scorer(scorer: Arc<dyn Scorer>, runtime: CleanupRuntime, timeout: Duration) -> Self {
        Self {
            inner: Arc::new(Inner { scorer, runtime }),
            timeout,
        }
    }
}

impl TranscriptCleaner for TractTranscriptCleaner {
    fn clean<'a>(
        &'a self,
        text: &'a str,
        language: &'a str,
        protected: &'a [String],
    ) -> BoxFuture<'a, Result<String, CleanupError>> {
        Box::pin(async move {
            if !english(language) {
                return Ok(text.to_owned());
            }
            let inner = Arc::clone(&self.inner);
            let raw = text.to_owned();
            let terms = protected.to_vec();
            let work = tokio::task::spawn_blocking(move || inner.clean(&raw, &terms));
            match tokio::time::timeout(self.timeout, work).await {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => Err(failed(format!("the local cleanup stopped: {error}"))),
                Err(_) => Err(failed("the local cleanup took too long")),
            }
        })
    }
}

// ---- The model bundle ----------------------------------------------------

/// Where the bundle's files live: the eco data directory's `models/cleanup-v3`.
pub fn model_dir() -> PathBuf {
    crate::paths::downloaded_model("cleanup-v3")
}

/// Whether every file of the bundle is there already, with its checksum.
fn present(dir: &Path, files: &[(&str, &str)]) -> bool {
    files.iter().all(|(name, sha256)| {
        std::fs::read(dir.join(name)).is_ok_and(|bytes| matches_digest(&bytes, sha256))
    })
}

/// Whether `bytes` have the SHA-256 `digest` names.
fn matches_digest(bytes: &[u8], digest: &str) -> bool {
    crate::installer::checksum(digest)
        .is_some_and(|expected| Sha256::digest(bytes).as_slice() == expected)
}

/// Download, check and unpack the bundle into `dir` unless it is there
/// already; nothing is written when the archive or any file has another checksum.
pub async fn install(client: &reqwest::Client, dir: &Path) -> Result<String, CleanupError> {
    install_from(client, dir, BUNDLE_URL, BUNDLE_SHA256, &BUNDLE_FILES).await
}

async fn install_from(
    client: &reqwest::Client,
    dir: &Path,
    url: &str,
    sha256: &str,
    files: &[(&str, &str)],
) -> Result<String, CleanupError> {
    if present(dir, files) {
        return Ok(format!("{} is up to date", dir.display()));
    }
    let bytes = client
        .get(url)
        .send()
        .await
        .map_err(|error| failed(format!("the cleanup model download failed: {error}")))?
        .error_for_status()
        .map_err(|error| failed(format!("the cleanup model download failed: {error}")))?
        .bytes()
        .await
        .map_err(|error| failed(format!("the cleanup model download failed: {error}")))?;
    if !matches_digest(&bytes, sha256) {
        return Err(failed(
            "the cleanup model archive does not match its checksum",
        ));
    }
    let unpacked = unpack(&bytes, files)?;
    std::fs::create_dir_all(dir).map_err(|error| failed(format!("{}: {error}", dir.display())))?;
    for (name, bytes) in unpacked {
        crate::config::replace_file(&dir.join(&name), &bytes, 0o644)
            .map_err(|error| failed(format!("{}/{name}: {error}", dir.display())))?;
    }
    Ok(format!("saved {}", dir.display()))
}

/// Each named file the archive holds, checked against its checksum before
/// anything is written.
fn unpack(archive: &[u8], files: &[(&str, &str)]) -> Result<Vec<(String, Vec<u8>)>, CleanupError> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|error| failed(format!("the cleanup model archive is unreadable: {error}")))?;
    let mut found = Vec::new();
    for (name, sha256) in files {
        let entry = zip
            .file_names()
            .filter_map(Result::ok)
            .find(|entry| entry.as_ref() == *name || entry.ends_with(&format!("/{name}")))
            .map(|entry| entry.into_owned())
            .ok_or_else(|| failed(format!("the cleanup model archive has no {name}")))?;
        let mut file = zip
            .by_name(&entry)
            .map_err(|error| failed(format!("the cleanup model archive's {entry}: {error}")))?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_FILE_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|error| failed(format!("the cleanup model archive's {entry}: {error}")))?;
        if !matches_digest(&bytes, sha256) {
            return Err(failed(format!(
                "the cleanup model archive's {name} does not match its checksum"
            )));
        }
        found.push(((*name).to_owned(), bytes));
    }
    Ok(found)
}

#[cfg(test)]
mod tests;
