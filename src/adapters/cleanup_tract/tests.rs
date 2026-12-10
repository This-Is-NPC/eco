//! The cleanup tagger's tokenizer, windows, runtime validation, bundle and
//! cleaner, on fakes; the real model runs in the ignored test below.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use super::*;

// ---- The tokenizer -------------------------------------------------------

/// A byte-level tokenizer that knows "he", "hel", "hello" and "lo".
fn tiny_json(prefix_space: bool) -> String {
    let mut vocab: serde_json::Map<String, Value> = byte_chars()
        .iter()
        .enumerate()
        .map(|(id, ch)| (ch.to_string(), json!(id)))
        .collect();
    for (offset, token) in [
        "he", "hel", "lo", "hello", "[CLS]", "[SEP]", "[PAD]", "[MASK]",
    ]
    .iter()
    .enumerate()
    {
        vocab.insert((*token).into(), json!(256 + offset));
    }
    json!({
        "added_tokens": [
            {"id": 260, "content": "[CLS]"},
            {"id": 261, "content": "[SEP]"},
            {"id": 262, "content": "[PAD]"},
            {"id": 263, "content": "[MASK]"},
        ],
        "normalizer": {"type": "NFC"},
        "pre_tokenizer": {"type": "ByteLevel", "add_prefix_space": prefix_space, "use_regex": true},
        "model": {"type": "BPE", "vocab": vocab,
                  "merges": [["h", "e"], "he l", ["l", "o"], ["hel", "lo"]]},
    })
    .to_string()
}

fn tiny() -> Bpe {
    Bpe::from_json(&tiny_json(false)).unwrap()
}

#[test]
fn a_word_merges_by_rank_and_splits_like_gpt2() {
    let bpe = tiny();
    assert_eq!(bpe.word("hello"), [259]);
    assert_eq!(bpe.word("helo"), [257, u32::from(b'o')]);
    // "'s" is a contraction, "," another piece, and "é" two bytes composed first.
    let quote = u32::from(b'\'');
    assert_eq!(
        bpe.word("hello's,"),
        [259, quote, u32::from(b's'), u32::from(b',')]
    );
    assert_eq!(bpe.word("e\u{301}"), [0xC3, 0xA9]);
    // An added token is cut out of a word.
    assert_eq!(bpe.word("hello[MASK]lo"), [259, 263, 258]);
    assert_eq!((bpe.cls, bpe.sep, bpe.pad), (260, 261, 262));
    assert_eq!(bpe.prefix_id("[MASK]").unwrap(), 263);
    assert!(bpe.prefix_id("<asr:qwen3>").is_err());
}

#[test]
fn gpt2_pieces_keep_a_single_space_with_its_group() {
    assert_eq!(pieces("hello"), ["hello"]);
    assert_eq!(pieces(" hello"), [" hello"]);
    assert_eq!(pieces("  hello"), ["  ", "hello"]);
    assert_eq!(pieces("it's"), ["it", "'s"]);
    assert_eq!(pieces("don't"), ["don", "'t"]);
    assert_eq!(pieces("we're"), ["we", "'re"]);
    assert_eq!(pieces("123,45"), ["123", ",", "45"]);
    assert_eq!(pieces("a--b"), ["a", "--", "b"]);
    assert_eq!(pieces(""), Vec::<&str>::new());
}

#[test]
fn a_long_line_is_read_in_windows_of_whole_words() {
    let bpe = tiny();
    let words = ["hello", "helo", "hello", "lo"].map(String::from);
    let windows = bpe.overlapping(&words, 5, &[], 0);
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].words, 0..2);
    assert_eq!(windows[0].input_ids, [260, 259, 257, 111, 261]);
    assert_eq!(windows[0].first, [1, 2]);
    assert_eq!(windows[1].words, 2..4);
    assert_eq!(windows[1].input_ids, [260, 259, 258, 261]);
    assert_eq!(windows[1].first, [1, 2]);
    assert!(bpe.overlapping(&[], 512, &[], 0).is_empty());
    // A word longer than a window is cut to fit one.
    let long = bpe.overlapping(&["helohelohelo".to_string()], 5, &[], 0);
    assert_eq!(long[0].input_ids.len(), 5);
    // A prefix takes room before the words.
    let with_prefix = bpe.overlapping(&words[..1], 6, &[99, 98], 0);
    assert_eq!(with_prefix[0].input_ids, [260, 99, 98, 259, 261]);
}

#[test]
fn a_tokenizer_the_model_was_not_trained_with_is_refused() {
    assert!(Bpe::from_json(&tiny_json(true)).is_err());
    assert!(Bpe::from_json("{}").is_err());
    let mut other: Value = serde_json::from_str(&tiny_json(false)).unwrap();
    other["model"]["type"] = json!("WordPiece");
    assert!(Bpe::from_json(&other.to_string()).is_err());
    let mut other: Value = serde_json::from_str(&tiny_json(false)).unwrap();
    other["normalizer"]["type"] = json!("NFD");
    assert!(Bpe::from_json(&other.to_string()).is_err());
    let mut other: Value = serde_json::from_str(&tiny_json(false)).unwrap();
    other["added_tokens"] = json!([]);
    assert!(Bpe::from_json(&other.to_string()).is_err());
}

// ---- The runtime file ----------------------------------------------------

fn runtime_json(schema_version: u32, max_seq_len: usize) -> String {
    json!({
        "schema_version": schema_version,
        "max_seq_len": max_seq_len,
        "action_crf": {
            "start": vec![0.0; ACTION_STATES],
            "end": vec![0.0; ACTION_STATES],
            "trans": vec![vec![0.0; ACTION_STATES]; ACTION_STATES],
        },
        "punct_pair": {"weight": vec![vec![0.0; 131]; PUNCT_CLASSES], "bias": vec![0.0; PUNCT_CLASSES]},
        "prefix_tokens": true,
        "decode": {},
        "schema": {"heads": {
            "action": ACTION_NAMES, "punct_edit": PUNCT_NAMES,
            "case_edit": CASE_NAMES, "span": SPAN_NAMES,
        }},
    })
    .to_string()
}

#[test]
fn a_runtime_is_read_with_its_defaults() {
    let (runtime, max_seq_len, prefix) = RuntimeFile::parse(&runtime_json(3, 512)).unwrap();
    assert_eq!(max_seq_len, 512);
    assert!(prefix);
    assert_eq!(runtime.decode, Decode::default());
}

#[test]
fn a_runtime_the_decoder_cannot_use_is_refused() {
    for wrong in [
        runtime_json(2, 512),
        runtime_json(3, 4),
        runtime_json(3, 513),
    ] {
        assert!(RuntimeFile::parse(&wrong).is_err(), "{wrong}");
    }
    let change = |path: &[&str], value: Value| {
        let mut file: Value = serde_json::from_str(&runtime_json(3, 512)).unwrap();
        let mut at = &mut file;
        for key in &path[..path.len() - 1] {
            at = &mut at[*key];
        }
        at[path[path.len() - 1]] = value;
        file.to_string()
    };
    assert!(RuntimeFile::parse(&change(&["action_crf", "start"], json!(vec![0.0; 14]))).is_err());
    assert!(
        RuntimeFile::parse(&change(
            &["punct_pair", "weight"],
            json!(vec![vec![0.0; 131]; 8])
        ))
        .is_err()
    );
    assert!(RuntimeFile::parse(&change(&["punct_pair", "bias"], json!(vec![0.0; 8]))).is_err());
    assert!(RuntimeFile::parse(&change(&["decode", "min_span_prob"], json!(1.5))).is_err());
    assert!(RuntimeFile::parse(&change(&["decode", "min_punct_edit_prob"], json!(-0.1))).is_err());
    assert!(RuntimeFile::parse(&change(&["decode", "keep_bias"], json!("much"))).is_err());
    assert!(RuntimeFile::parse(&change(&["schema", "heads", "action"], json!(["KEEP"]))).is_err());
    assert!(
        RuntimeFile::parse(&change(
            &["action_crf", "trans"],
            json!(vec![vec![0.0; 15]; 14])
        ))
        .is_err()
    );
}

// ---- Windows and stitching ----------------------------------------------

struct FakeRunner {
    calls: Mutex<Vec<Vec<i32>>>,
}

impl FakeRunner {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl Runner for FakeRunner {
    fn run(&self, ids: &[i32]) -> Result<Vec<Vec<f32>>, CleanupError> {
        self.calls.lock().unwrap().push(ids.to_vec());
        let widths = [ACTION_STATES, PUNCT_DIM, PUNCT_DIM, CASE_CLASSES];
        Ok(widths
            .into_iter()
            .enumerate()
            .map(|(head, width)| {
                (0..ids.len())
                    .flat_map(|at| (0..width).map(move |w| (at * 100 + head * 10 + w) as f32))
                    .collect()
            })
            .collect())
    }
}

fn window(words: std::ops::Range<usize>, first: &[usize], ids: usize) -> Window {
    Window {
        words,
        input_ids: vec![0; ids],
        first: first.to_vec(),
    }
}

#[test]
fn the_furthest_window_from_an_edge_scores_each_atom_and_ties_keep_the_earlier() {
    let runner = FakeRunner::new();
    let windows = vec![window(0..3, &[1, 2, 3], 5), window(1..4, &[1, 2, 3], 5)];
    let logits = stitch(4, windows, |ids| runner.run(ids)).unwrap();
    // Atom 1 is local 1 of window 0 (margin 2) but local 0 of window 1 (margin 1).
    // Atom 2 is local 2 of window 0 (margin 1) but local 1 of window 1 (margin 2).
    assert_eq!(logits[0].action[0], 100.0);
    assert_eq!(logits[1].action[0], 200.0);
    assert_eq!(logits[2].action[0], 200.0);
    assert_eq!(logits[3].action[0], 300.0);
    // The projections are the chosen position's rows.
    assert_eq!(logits[2].left[0], 210.0);
    assert_eq!(logits[2].left[1], 211.0);
    // Equal margins keep the earlier window.
    let runner = FakeRunner::new();
    let logits = stitch(
        1,
        vec![window(0..1, &[1], 3), window(0..1, &[2], 4)],
        |ids| runner.run(ids),
    )
    .unwrap();
    assert_eq!(logits[0].action[0], 100.0);
}

#[test]
fn a_window_that_scores_nothing_or_the_wrong_width_is_an_error() {
    let runner = FakeRunner::new();
    // Word 1 is covered by no window.
    assert!(stitch(2, vec![window(0..1, &[1], 3)], |ids| runner.run(ids)).is_err());
    assert!(stitch(1, vec![window(0..1, &[], 3)], |ids| runner.run(ids)).is_err());
    let bad = |_: &[i32]| Ok(vec![vec![0.0; 2]; 4]);
    assert!(stitch(1, vec![window(0..1, &[1], 3)], bad).is_err());
    let failing = |_: &[i32]| Err(failed("no model"));
    assert_eq!(
        stitch(1, vec![window(0..1, &[1], 3)], failing)
            .unwrap_err()
            .0,
        "no model"
    );
}

#[test]
fn a_window_compiles_for_the_smallest_bucket_that_holds_it() {
    assert_eq!(bucket_for(1), Some(32));
    assert_eq!(bucket_for(32), Some(32));
    assert_eq!(bucket_for(33), Some(64));
    assert_eq!(bucket_for(100), Some(128));
    assert_eq!(bucket_for(256), Some(256));
    assert_eq!(bucket_for(257), None);
}

#[test]
fn a_scorer_windows_a_long_line_and_stitches_every_atom() {
    let runner = Arc::new(FakeRunner::new());
    let scorer = TractScorer {
        bpe: tiny(),
        prefix: vec![],
        max_tokens: 5,
        runner: runner.clone(),
    };
    let words = ["hello", "helo", "hello", "lo"].map(String::from);
    let logits = scorer.score(&words).unwrap();
    assert_eq!(logits.len(), 4);
    // Overlapping windows: 0..2, then 1..3, then 2..4.
    assert_eq!(runner.calls.lock().unwrap().len(), 3);
}

// ---- The cleaner ---------------------------------------------------------

struct FakeScorer {
    result: Result<Vec<HeadLogits>, String>,
    calls: AtomicUsize,
    delay: Duration,
}

impl FakeScorer {
    fn returning(result: Result<Vec<HeadLogits>, String>) -> Arc<Self> {
        Arc::new(Self {
            result,
            calls: AtomicUsize::new(0),
            delay: Duration::ZERO,
        })
    }
}

impl Scorer for FakeScorer {
    fn score(&self, _words: &[String]) -> Result<Vec<HeadLogits>, CleanupError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.result.clone().map_err(failed)
    }
}

struct PanicScorer;

impl Scorer for PanicScorer {
    fn score(&self, _words: &[String]) -> Result<Vec<HeadLogits>, CleanupError> {
        panic!("the English tagger must not run")
    }
}

fn runtime() -> CleanupRuntime {
    let mut weight = vec![vec![0f32; 131]; PUNCT_CLASSES];
    // A period wins when the left atom already ends like a sentence.
    weight[3][129] = 1.0;
    CleanupRuntime {
        action: Crf::new(
            &[0.0; ACTION_STATES],
            &[0.0; ACTION_STATES],
            &vec![vec![0.0; ACTION_STATES]; ACTION_STATES],
        )
        .unwrap(),
        pair: PairReadout::new(&weight, &[0.0; PUNCT_CLASSES]).unwrap(),
        decode: Decode {
            min_punct_edit_prob: 0.0,
            min_nonseam_punct_edit_prob: 0.0,
            ..Decode::default()
        },
    }
}

fn cleaner(scorer: Arc<dyn Scorer>) -> TractTranscriptCleaner {
    TractTranscriptCleaner::with_scorer(scorer, runtime(), Duration::from_secs(1))
}

#[tokio::test]
async fn a_line_is_cleaned_on_device_and_a_filler_goes() {
    let mut rows = vec![HeadLogits::default(); 2];
    rows[0].action[3] = 30.0; // S_FILLER on "Um,"
    let scorer = FakeScorer::returning(Ok(rows));
    let cleaned = cleaner(scorer.clone())
        .clean("Um, hello", "en", &[])
        .await
        .unwrap();
    // The line began uppercase, so its first survivor is capitalized.
    assert_eq!(cleaned, "Hello");
    assert_eq!(scorer.calls.load(Ordering::SeqCst), 1);
    // A capitalized survivor stays as the tagger wrote it.
    let mut rows = vec![HeadLogits::default(); 1];
    rows[0].case[1] = 30.0; // CAP_FIRST
    let scorer = FakeScorer::returning(Ok(rows));
    assert_eq!(
        cleaner(scorer).clean("hello", "en-US", &[]).await.unwrap(),
        "Hello"
    );
}

#[tokio::test]
async fn a_non_english_line_is_kept_without_running_the_english_tagger() {
    for language in ["pt", "pt-BR", "ja", "es"] {
        let cleaned = cleaner(Arc::new(PanicScorer))
            .clean("olá, tudo bem", language, &[])
            .await
            .unwrap();
        assert_eq!(cleaned, "olá, tudo bem");
    }
}

#[tokio::test]
async fn a_tagger_that_fails_leaves_the_line() {
    let scorer = FakeScorer::returning(Err("the model closed".into()));
    let failure = cleaner(scorer).clean("hello", "en", &[]).await.unwrap_err();
    assert_eq!(failure.0, "the model closed");
    // The atom count must match the scorer's.
    let scorer = FakeScorer::returning(Ok(vec![HeadLogits::default()]));
    assert!(cleaner(scorer).clean("two atoms", "en", &[]).await.is_err());
}

#[tokio::test]
async fn a_line_with_nothing_to_tag_is_kept() {
    let scorer = FakeScorer::returning(Ok(vec![]));
    assert_eq!(cleaner(scorer).clean("  ", "en", &[]).await.unwrap(), "  ");
}

#[tokio::test]
async fn a_tagger_that_stops_uncleanly_is_an_error() {
    let failure = cleaner(Arc::new(PanicScorer))
        .clean("hello", "en", &[])
        .await
        .unwrap_err();
    assert!(failure.0.contains("stopped"), "{}", failure.0);
}

#[tokio::test]
async fn a_cleanup_that_takes_too_long_is_an_error() {
    let scorer = Arc::new(FakeScorer {
        result: Ok(vec![HeadLogits::default()]),
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(200),
    });
    let cleaner = TractTranscriptCleaner::with_scorer(scorer, runtime(), Duration::from_millis(20));
    let failure = cleaner.clean("hello", "en", &[]).await.unwrap_err();
    assert!(failure.0.contains("took too long"), "{}", failure.0);
}

#[test]
fn a_rendition_that_loses_what_was_said_is_vetoed() {
    assert_eq!(
        accept("hello world", "Hello, world.", &[]).unwrap(),
        "Hello, world."
    );
    assert_eq!(
        accept("42 left", "left", &[]).unwrap_err().0,
        "the cleaned line loses the number \"42\""
    );
    assert_eq!(
        accept(
            "Subi no Kubernetes.",
            "Subi no cluster.",
            &["Kubernetes".into()]
        )
        .unwrap_err()
        .0,
        "the cleaned line loses the term \"Kubernetes\""
    );
}

#[test]
fn only_english_or_an_unknown_language_runs_the_tagger() {
    for code in ["", "auto", "en", "en-US", "en_GB"] {
        assert!(english(code), "{code}");
    }
    for other in ["pt", "pt-BR", "ja", "es", "fr", "de"] {
        assert!(!english(other), "{other}");
    }
}

// ---- Loading the bundle --------------------------------------------------

fn write_bundle(dir: &Path, runtime: &str, tokenizer: &str, model: &str) {
    std::fs::write(dir.join(RUNTIME_FILE), runtime).unwrap();
    std::fs::write(dir.join(TOKENIZER_FILE), tokenizer).unwrap();
    std::fs::write(dir.join(MODEL_FILE), model).unwrap();
}

#[test]
fn a_bundle_that_is_missing_or_wrong_is_refused() {
    let load_err = |dir: &Path| {
        TractTranscriptCleaner::load(dir, Duration::from_secs(1))
            .err()
            .expect("refused")
    };
    let dir = tempfile::tempdir().unwrap();
    let missing = load_err(&dir.path().join("none"));
    assert!(missing.0.contains("runtime.json"), "{}", missing.0);

    let bad_runtime = load_err(dir.path());
    assert!(bad_runtime.0.contains("runtime.json"), "{}", bad_runtime.0);

    write_bundle(
        dir.path(),
        &runtime_json(2, 512),
        &tiny_json(false),
        "not onnx",
    );
    let old_schema = load_err(dir.path());
    assert!(old_schema.0.contains("schema_version"), "{}", old_schema.0);

    write_bundle(dir.path(), &runtime_json(3, 512), "{}", "not onnx");
    let bad_tokenizer = load_err(dir.path());
    assert!(bad_tokenizer.0.contains("tokenizer"), "{}", bad_tokenizer.0);

    write_bundle(
        dir.path(),
        &runtime_json(3, 512),
        &tiny_json(false),
        "not onnx",
    );
    let bad_model = load_err(dir.path());
    assert!(!bad_model.0.is_empty());
}

// ---- The bundle ----------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

const ONNX: &[u8] = b"onnx weights";
const RUNTIME: &[u8] = b"{\"schema_version\": 3}";
const TOKENIZER: &[u8] = b"{\"model\": {}}";

fn bundle() -> Vec<u8> {
    zip_of(&[
        ("cleanup-v3/cleanup_tagger_v3.int8.onnx", ONNX),
        ("cleanup-v3/runtime.json", RUNTIME),
        ("cleanup-v3/tokenizer.json", TOKENIZER),
    ])
}

fn files<'a>(onnx: &'a str, runtime: &'a str, tokenizer: &'a str) -> [(&'a str, &'a str); 3] {
    [
        (MODEL_FILE, onnx),
        (RUNTIME_FILE, runtime),
        (TOKENIZER_FILE, tokenizer),
    ]
}

#[tokio::test]
async fn a_checked_bundle_is_unpacked_and_written_once() {
    let dir = tempfile::tempdir().unwrap();
    let archive = bundle();
    let (onnx, runtime, tokenizer) = (hex(ONNX), hex(RUNTIME), hex(TOKENIZER));
    let files = files(&onnx, &runtime, &tokenizer);
    let (base, _) = crate::adapters::http::testing::serve_once(200, archive.clone()).await;
    let client = crate::adapters::http::client(None).unwrap();
    let done = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&archive),
        &files,
    )
    .await
    .unwrap();
    assert_eq!(done, format!("saved {}", dir.path().display()));
    for (name, bytes) in [
        (MODEL_FILE, ONNX),
        (RUNTIME_FILE, RUNTIME),
        (TOKENIZER_FILE, TOKENIZER),
    ] {
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), bytes);
    }
    // The second call reads what is there and asks the network nothing.
    let (base, seen) = crate::adapters::http::testing::serve_once(500, Vec::new()).await;
    let done = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&archive),
        &files,
    )
    .await
    .unwrap();
    assert_eq!(done, format!("{} is up to date", dir.path().display()));
    assert!(seen.lock().unwrap().head.is_empty());
    // A file that changed is fetched again.
    std::fs::write(dir.path().join(RUNTIME_FILE), b"half written").unwrap();
    let (base, _) = crate::adapters::http::testing::serve_once(200, archive.clone()).await;
    let done = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&archive),
        &files,
    )
    .await
    .unwrap();
    assert_eq!(done, format!("saved {}", dir.path().display()));
    assert_eq!(
        std::fs::read(dir.path().join(RUNTIME_FILE)).unwrap(),
        RUNTIME
    );
}

#[tokio::test]
async fn a_bundle_with_another_checksum_writes_nothing() {
    let client = crate::adapters::http::client(None).unwrap();
    let archive = bundle();
    let (onnx, runtime, tokenizer) = (hex(ONNX), hex(RUNTIME), hex(TOKENIZER));
    let good = files(&onnx, &runtime, &tokenizer);

    // The archive is not the pinned one.
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = crate::adapters::http::testing::serve_once(200, archive.clone()).await;
    let failure = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(b"another archive"),
        &good,
    )
    .await
    .unwrap_err();
    assert!(failure.0.contains("archive"), "{}", failure.0);
    assert!(!dir.path().join(MODEL_FILE).exists());

    // One file in it is not the pinned one.
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = crate::adapters::http::testing::serve_once(200, archive.clone()).await;
    let other = hex(b"another runtime");
    let wrong = files(&onnx, &other, &tokenizer);
    let failure = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&archive),
        &wrong,
    )
    .await
    .unwrap_err();
    assert!(failure.0.contains("runtime.json"), "{}", failure.0);
    assert!(!dir.path().join(MODEL_FILE).exists());
    assert!(!dir.path().join(RUNTIME_FILE).exists());

    // An archive without one of the files.
    let dir = tempfile::tempdir().unwrap();
    let short = zip_of(&[("cleanup-v3/runtime.json", RUNTIME)]);
    let (base, _) = crate::adapters::http::testing::serve_once(200, short.clone()).await;
    let failure = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&short),
        &good,
    )
    .await
    .unwrap_err();
    assert!(
        failure.0.contains("cleanup_tagger_v3.int8.onnx"),
        "{}",
        failure.0
    );

    // Not an archive at all.
    let dir = tempfile::tempdir().unwrap();
    let junk = b"not a zip".to_vec();
    let (base, _) = crate::adapters::http::testing::serve_once(200, junk.clone()).await;
    let failure = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&junk),
        &good,
    )
    .await
    .unwrap_err();
    assert!(failure.0.contains("unreadable"), "{}", failure.0);
}

#[tokio::test]
async fn a_download_that_fails_is_an_error_and_writes_nothing() {
    let client = crate::adapters::http::client(None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = crate::adapters::http::testing::serve_once(404, Vec::new()).await;
    let failure = install_from(
        &client,
        dir.path(),
        &format!("{base}/bundle.zip"),
        &hex(&bundle()),
        &files(&hex(ONNX), &hex(RUNTIME), &hex(TOKENIZER)),
    )
    .await
    .unwrap_err();
    assert!(failure.0.contains("download failed"), "{}", failure.0);
    assert!(!dir.path().join(MODEL_FILE).exists());
}

#[test]
fn the_bundle_lives_in_the_data_directorys_models() {
    assert!(
        model_dir().ends_with(
            std::path::Path::new("eco")
                .join("models")
                .join("cleanup-v3")
        ),
        "{:?}",
        model_dir()
    );
}

// ---- The real model ------------------------------------------------------

/// Unpack the real archive as the release ships it. Needs the downloaded
/// archive: `ECO_CLEANUP_ARCHIVE=... cargo test --lib cleanup_tract -- --ignored`
#[test]
#[ignore = "needs the real archive in ECO_CLEANUP_ARCHIVE"]
fn the_real_archive_unpacks_to_the_pinned_files() {
    let path = std::env::var("ECO_CLEANUP_ARCHIVE").expect("set ECO_CLEANUP_ARCHIVE to the zip");
    let bytes = std::fs::read(path).unwrap();
    assert!(matches_digest(&bytes, BUNDLE_SHA256));
    let files = unpack(&bytes, &BUNDLE_FILES).unwrap();
    assert_eq!(
        files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        [MODEL_FILE, RUNTIME_FILE, TOKENIZER_FILE]
    );
}

/// Run the real bundle on English and non-English lines, print each
/// rendition with its latency, and the peak memory. Needs the downloaded
/// bundle: `ECO_CLEANUP_MODEL_DIR=... cargo test --lib cleanup_tract -- --ignored --nocapture`
#[test]
#[ignore = "needs the cleanup-v3 bundle in ECO_CLEANUP_MODEL_DIR"]
fn the_real_bundle_cleans_english_and_keeps_other_languages() {
    let dir = std::env::var("ECO_CLEANUP_MODEL_DIR")
        .expect("set ECO_CLEANUP_MODEL_DIR to the cleanup-v3 bundle");
    let cleaner = TractTranscriptCleaner::load(Path::new(&dir), Duration::from_secs(30)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let cases = [
        "Um, I think, like, we should ship v2.1 without, uh, breaking src/main.rs.",
        "So, uh, we was going to, going to send the notes at two thirty, actually let's meet tomorrow.",
        "I mean, the the issue is, is that the API returns 42 items, not 24.",
        "It was like super flaky, and she was like we should wait.",
        "Can you, um, open the file at /usr/bin/eco with --verbose?",
    ];
    for raw in cases {
        let start = std::time::Instant::now();
        let cleaned = runtime
            .block_on(cleaner.clean(raw, "en", &["src/main.rs".into(), "eco".into()]))
            .unwrap();
        println!(
            "{:>6.1} ms  {raw:?} -> {cleaned:?}",
            start.elapsed().as_secs_f64() * 1e3
        );
        assert!(!cleaned.is_empty());
        assert!(cleaned.contains("src/main.rs") || !raw.contains("src/main.rs"));
        assert!(cleaned.contains("/usr/bin/eco") || !raw.contains("/usr/bin/eco"));
        assert!(cleaned.contains("42") && cleaned.contains("24") || !raw.contains("42"));
    }
    // A non-English line is returned untouched, the tagger never asked.
    for language in ["pt", "ja", "es"] {
        let raw = "Olá, tudo bem?";
        assert_eq!(
            runtime.block_on(cleaner.clean(raw, language, &[])).unwrap(),
            raw
        );
    }
    // Warm latency, one line per window length: the first run of each compiles
    // its plan, which is then kept.
    let long = "So, uh, we was going to send the notes at two thirty and then, um, we should, like, check the config at /usr/bin/eco with --verbose before the meeting, because the API returns 42 items, not 24, and the tokenizer, uh, needs the file src/main.rs to be, like, readable, and then we can ship v2.1 together with the rest of the team, actually let's meet tomorrow at noon.".repeat(3);
    for raw in [
        "Um, I think, like, we should ship v2.1 without, uh, breaking src/main.rs.",
        "I mean, the the issue is, is that the API returns 42 items, not 24, and the path is /usr/bin/eco with --verbose, so can you, um, open it and check the log at https://x.test/a--b?q=1 before, uh, we ship?",
        long.as_str(),
    ] {
        let _ = runtime.block_on(cleaner.clean(raw, "en", &[])).unwrap();
        let mut times = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            runtime.block_on(cleaner.clean(raw, "en", &[])).unwrap();
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{} atoms  p50 {:.1} ms  p95 {:.1} ms",
            crate::domain::cleanup_crf::Atoms::new(raw).items.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100]
        );
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        for line in status
            .lines()
            .filter(|line| line.starts_with("VmHWM") || line.starts_with("VmRSS"))
        {
            println!("{line}");
        }
    }
}
