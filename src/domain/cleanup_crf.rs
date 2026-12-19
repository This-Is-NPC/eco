//! The on-device cleanup tagger's decoder: lossless atoms, the action CRF with
//! its structural masks and joint span gate, and the punctuation and case
//! readouts that render a cleaned line. It knows no model or file: the adapter
//! runs the tagger and hands its per-atom logits here.

use unicode_normalization::UnicodeNormalization;

/// The action classes of the tagger, in the model's order.
pub const ACTION_STATES: usize = 15;
/// The punctuation classes between two survivors.
pub const PUNCT_CLASSES: usize = 9;
/// The pair readout's features: two projections of 64 and three flags.
pub const PAIR_FEATURES: usize = 131;
/// The width of each survivor's punctuation projection.
pub const PUNCT_DIM: usize = 64;
/// The case classes of one atom.
pub const CASE_CLASSES: usize = 4;

/// Minus infinity, as the masks write it.
const NEG: f64 = f64::NEG_INFINITY;

/// One atom of a line: its exact core and the separator after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Atom<'a> {
    pub core: &'a str,
    pub trailing_sep: &'a str,
}

/// A line split into atoms, with the whitespace before the first.
#[derive(Debug)]
pub struct Atoms<'a> {
    pub leading: &'a str,
    pub items: Vec<Atom<'a>>,
}

/// Whether `ch` is a CJK scalar or full-width punctuation, which stands alone.
pub fn cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff |
        0x20000..=0x323af | 0x3000..=0x303f | 0xff01..=0xff60 | 0xffe0..=0xffee)
}

impl<'a> Atoms<'a> {
    /// Split `text` losslessly: ASCII punctuation stays on its word, CJK
    /// scalars and full-width punctuation are atoms of their own, attached
    /// dashes belong to the separator before them, and URLs, emails and
    /// leading flags stay opaque.
    pub fn new(text: &'a str) -> Self {
        let first = text
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(text.len());
        let mut out = Self {
            leading: &text[..first],
            items: Vec::new(),
        };
        let mut pos = first;
        while pos < text.len() {
            let start = pos;
            let end = text[pos..]
                .find(char::is_whitespace)
                .map_or(text.len(), |n| pos + n);
            let token = &text[pos..end];
            let opaque = token.contains("://") || token.contains('@') || token.starts_with("--");
            if opaque {
                pos = end;
            } else {
                let ch = text[pos..].chars().next().expect("nonempty suffix");
                pos += ch.len_utf8();
                if !cjk(ch) {
                    while pos < end {
                        let ch = text[pos..].chars().next().expect("nonempty suffix");
                        if cjk(ch) || matches!(ch, '—' | '–') || text[pos..].starts_with("--") {
                            break;
                        }
                        pos += ch.len_utf8();
                    }
                }
            }
            let core_end = pos;
            while pos < text.len() {
                let ch = text[pos..].chars().next().expect("nonempty suffix");
                if ch.is_whitespace() || matches!(ch, '—' | '–') {
                    pos += ch.len_utf8();
                } else if text[pos..].starts_with("--") && pos == core_end {
                    pos += 2;
                } else {
                    break;
                }
            }
            out.items.push(Atom {
                core: &text[start..core_end],
                trailing_sep: &text[core_end..pos],
            });
        }
        out
    }

    /// What the tagger reads for each atom: its core and separator, the
    /// separator's trailing whitespace dropped.
    pub fn model_words(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|atom| format!("{}{}", atom.core, atom.trailing_sep.trim_end()))
            .collect()
    }
}

/// What happens to an atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Keep,
    DeleteOpener,
    DeleteFiller,
    DeleteRestart,
    DeleteCorrection,
}

impl Action {
    pub fn is_delete(self) -> bool {
        self != Self::Keep
    }
}

/// The action of a CRF state: KEEP, or the kind of deletion its tag names.
pub fn action(state: usize) -> Action {
    match state {
        0 => Action::Keep,
        1 | 2 => Action::DeleteOpener,
        3..=6 => Action::DeleteFiller,
        7..=10 => Action::DeleteRestart,
        _ => Action::DeleteCorrection,
    }
}

/// One atom's logits from the tagger: the action emissions, the projections
/// that score the punctuation after it and before its neighbour, and the case.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadLogits {
    pub action: [f32; ACTION_STATES],
    pub left: [f32; PUNCT_DIM],
    pub right: [f32; PUNCT_DIM],
    pub case: [f32; CASE_CLASSES],
}

impl Default for HeadLogits {
    fn default() -> Self {
        Self {
            action: [0.0; ACTION_STATES],
            left: [0.0; PUNCT_DIM],
            right: [0.0; PUNCT_DIM],
            case: [0.0; CASE_CLASSES],
        }
    }
}

/// A conditional random field over `N` states: entry, exit and transition scores.
#[derive(Clone, Debug, PartialEq)]
pub struct Crf<const N: usize> {
    start: [f64; N],
    end: [f64; N],
    trans: [[f64; N]; N],
}

fn array<const N: usize>(values: &[f64]) -> [f64; N] {
    std::array::from_fn(|i| values[i])
}

impl<const N: usize> Crf<N> {
    /// A CRF with no learned weights, for the masks alone.
    #[cfg(test)]
    fn zeros() -> Self {
        Self {
            start: [0.0; N],
            end: [0.0; N],
            trans: [[0.0; N]; N],
        }
    }

    /// A CRF from its dimensions, refusing any that is not `N` or not finite.
    pub fn new(start: &[f64], end: &[f64], trans: &[Vec<f64>]) -> Result<Self, String> {
        if start.len() != N
            || end.len() != N
            || trans.len() != N
            || trans.iter().any(|row| row.len() != N)
            || start
                .iter()
                .chain(end)
                .chain(trans.iter().flatten())
                .any(|value| !value.is_finite())
        {
            return Err(format!(
                "the cleanup CRF must be {N} states of finite weights"
            ));
        }
        Ok(Self {
            start: array(start),
            end: array(end),
            trans: std::array::from_fn(|i| array(&trans[i])),
        })
    }

    /// The best-scoring legal path through `emissions`.
    pub fn viterbi(&self, emissions: &[[f32; N]]) -> Vec<usize> {
        if emissions.is_empty() {
            return Vec::new();
        }
        let mut prev =
            std::array::from_fn::<_, N, _>(|j| self.start[j] + f64::from(emissions[0][j]));
        let mut back = vec![[0usize; N]; emissions.len()];
        for (t, row) in emissions.iter().enumerate().skip(1) {
            prev = std::array::from_fn(|j| {
                let from = argmax((0..N).map(|i| prev[i] + self.trans[i][j]));
                back[t][j] = from;
                prev[from] + self.trans[from][j] + f64::from(row[j])
            });
        }
        let mut path = vec![0; emissions.len()];
        let last = path.len() - 1;
        path[last] = argmax((0..N).map(|i| prev[i] + self.end[i]));
        for t in (1..path.len()).rev() {
            path[t - 1] = back[t][path[t]];
        }
        path
    }

    fn forward(&self, row: &[f32; N], prev: &[f64; N], deleted: bool) -> [f64; N] {
        std::array::from_fn(|j| {
            if deleted && j == 0 {
                NEG
            } else {
                f64::from(row[j]) + lse((0..N).map(|i| prev[i] + self.trans[i][j]))
            }
        })
    }

    fn posteriors(&self, emissions: &[[f32; N]]) -> Option<Posteriors<N>> {
        let n = emissions.len();
        debug_assert!(n > 0, "a gated path has a position");
        let mut alpha = vec![[NEG; N]; n];
        alpha[0] = std::array::from_fn(|j| self.start[j] + f64::from(emissions[0][j]));
        for t in 1..n {
            alpha[t] = self.forward(&emissions[t], &alpha[t - 1], false);
        }
        let mut beta = vec![[NEG; N]; n];
        beta[n - 1].copy_from_slice(&self.end);
        for t in (0..n - 1).rev() {
            beta[t] = std::array::from_fn(|i| {
                lse((0..N)
                    .map(|j| self.trans[i][j] + f64::from(emissions[t + 1][j]) + beta[t + 1][j]))
            });
        }
        let z = lse((0..N).map(|i| alpha[n - 1][i] + self.end[i]));
        z.is_finite().then_some(Posteriors { alpha, beta, z })
    }

    /// The Viterbi path with every maximal non-KEEP interval kept only when
    /// the joint posterior that all of it is non-KEEP reaches `floor`; the
    /// rest of the path is unrestricted context, not a product of marginals.
    pub fn gated(&self, emissions: &[[f32; N]], floor: f64) -> Vec<usize> {
        let mut path = self.viterbi(emissions);
        if path.is_empty() {
            return path;
        }
        let Some(Posteriors { alpha, beta, z }) = self.posteriors(emissions) else {
            return vec![0; path.len()];
        };
        let n = path.len();
        let mut a = 0;
        while a < n {
            if path[a] == 0 {
                a += 1;
                continue;
            }
            let b = (a..n).find(|&t| path[t] == 0).unwrap_or(n);
            let mut restricted = alpha[a];
            restricted[0] = NEG;
            for row in &emissions[a + 1..b] {
                restricted = self.forward(row, &restricted, true);
            }
            let mass = lse((1..N).map(|j| restricted[j] + beta[b - 1][j]));
            if (mass - z).exp() < floor {
                path[a..b].fill(0);
            }
            a = b;
        }
        path
    }
}

struct Posteriors<const N: usize> {
    alpha: Vec<[f64; N]>,
    beta: Vec<[f64; N]>,
    z: f64,
}

fn argmax(values: impl Iterator<Item = f64>) -> usize {
    let mut best = (0, NEG);
    for (i, value) in values.enumerate() {
        if value > best.1 {
            best = (i, value);
        }
    }
    best.0
}

/// The log-sum-exp of the finite values, ignoring minus infinity.
fn lse(values: impl Iterator<Item = f64>) -> f64 {
    values.fold(NEG, |a, b| {
        if a == NEG {
            b
        } else if b == NEG {
            a
        } else {
            a.max(b) + (-(a - b).abs()).exp().ln_1p()
        }
    })
}

/// Whether a path may start (or continue from a state that allows a start) at
/// state `j`.
fn begins(j: usize) -> bool {
    matches!(j, 0 | 1 | 3 | 4 | 7 | 8 | 11)
}

/// Whether the action CRF may move from state `i` to `j`: fillers, restarts and
/// reparanda only continue or close themselves, openers and cues may continue
/// or start again, and every other state only starts.
pub fn action_allowed(i: usize, j: usize) -> bool {
    match i {
        4 | 5 => matches!(j, 5 | 6),
        8 | 9 => matches!(j, 9 | 10),
        11 | 12 => matches!(j, 12 | 13),
        1 | 2 => j == 2 || begins(j),
        13 | 14 => j == 14 || begins(j),
        _ => begins(j),
    }
}

/// The action CRF with its structural masks applied and `keep_bias` once at
/// each KEEP-to-deletion start, BOS counting as a virtual KEEP.
pub fn action_crf(weights: &Crf<ACTION_STATES>, keep_bias: f64) -> Crf<ACTION_STATES> {
    let mut crf = weights.clone();
    for j in 0..ACTION_STATES {
        crf.start[j] = if begins(j) {
            crf.start[j] - if j != 0 { keep_bias } else { 0.0 }
        } else {
            NEG
        };
        if matches!(j, 4 | 5 | 8 | 9 | 11 | 12) {
            crf.end[j] = NEG;
        }
        for i in 0..ACTION_STATES {
            crf.trans[i][j] = if action_allowed(i, j) {
                crf.trans[i][j] - if i == 0 && j != 0 { keep_bias } else { 0.0 }
            } else {
                NEG
            };
        }
    }
    crf
}

/// The decode thresholds and bias of `runtime.json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decode {
    pub keep_bias: f64,
    pub min_span_prob: f64,
    pub min_punct_edit_prob: f64,
    pub min_nonseam_punct_edit_prob: f64,
    pub min_case_edit_prob: f64,
    pub delete_openers: bool,
}

impl Default for Decode {
    fn default() -> Self {
        Self {
            keep_bias: 0.2,
            min_span_prob: 0.5,
            min_punct_edit_prob: 0.95,
            min_nonseam_punct_edit_prob: 0.85,
            min_case_edit_prob: 0.95,
            delete_openers: false,
        }
    }
}

/// The pair readout: a score for each punctuation class over the 131 features.
#[derive(Clone, Debug, PartialEq)]
pub struct PairReadout {
    weight: [[f32; PAIR_FEATURES]; PUNCT_CLASSES],
    bias: [f32; PUNCT_CLASSES],
}

impl PairReadout {
    pub fn new(weight: &[Vec<f32>], bias: &[f32]) -> Result<Self, String> {
        if weight.len() != PUNCT_CLASSES
            || bias.len() != PUNCT_CLASSES
            || weight.iter().any(|row| row.len() != PAIR_FEATURES)
            || weight
                .iter()
                .flatten()
                .chain(bias)
                .any(|value| !value.is_finite())
        {
            return Err(format!(
                "the cleanup pair readout must be finite weight[{PUNCT_CLASSES}][{PAIR_FEATURES}] and bias[{PUNCT_CLASSES}]"
            ));
        }
        Ok(Self {
            weight: std::array::from_fn(|i| std::array::from_fn(|j| weight[i][j])),
            bias: std::array::from_fn(|i| bias[i]),
        })
    }
}

/// What the tagger's logits and weights are decoded with.
#[derive(Clone, Debug, PartialEq)]
pub struct CleanupRuntime {
    pub action: Crf<ACTION_STATES>,
    pub pair: PairReadout,
    pub decode: Decode,
}

impl CleanupRuntime {
    /// The cleaned line: the gated action path over `atoms`, then the pair and
    /// case readouts, refused nothing here but what the model's own safety
    /// restores. `protected` is the terms a deletion may not lose.
    pub fn decode(&self, atoms: &Atoms<'_>, logits: &[HeadLogits], protected: &[String]) -> String {
        if atoms.items.is_empty() {
            return atoms.leading.to_owned();
        }
        let mut emissions: Vec<[f32; ACTION_STATES]> =
            logits.iter().map(|row| row.action).collect();
        if !self.decode.delete_openers {
            for row in &mut emissions {
                row[1] = f32::NEG_INFINITY;
                row[2] = f32::NEG_INFINITY;
            }
        }
        let states = action_crf(&self.action, self.decode.keep_bias)
            .gated(&emissions, self.decode.min_span_prob);
        let mut actions: Vec<Action> = states.iter().map(|&state| action(state)).collect();
        let paired: Vec<bool> = states.iter().map(|state| *state >= 11).collect();
        let words: Vec<&str> = atoms.items.iter().map(|atom| atom.core).collect();
        enforce_safety(&words, &mut actions, &paired, protected);
        render(atoms, logits, &actions, &self.pair, self.decode)
    }
}

/// The winning class, only when its posterior meets `floor`; else KEEP_RAW.
fn winner(logits: &[f32], floor: f64) -> usize {
    let peak = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let best = logits.iter().position(|&v| v == peak).unwrap_or(0);
    let total: f64 = logits.iter().map(|&v| f64::from(v - peak).exp()).sum();
    if total.recip() >= floor { best } else { 0 }
}

/// CAP_FIRST and LOWER_FIRST change only the first scalar; ALL_CAPS the whole atom.
fn casing(raw: &str, edit: usize) -> String {
    let mut chars = raw.chars();
    let Some(ch) = chars.next() else {
        return String::new();
    };
    match edit {
        1 => ch.to_uppercase().chain(chars).collect(),
        2 => ch.to_lowercase().chain(chars).collect(),
        3 => raw.to_uppercase(),
        _ => raw.to_owned(),
    }
}

/// The atom's core with the punctuation `edit` asks for, and the separator
/// after it, a dash-only separator becoming a space unless the neighbour is CJK.
fn punctuation(core: &str, sep: &str, edit: usize, next: Option<&str>) -> (String, String) {
    if edit == 0 {
        return (core.into(), sep.into());
    }
    let end = core
        .trim_end_matches(['"', '\'', '”', '’', ')', ']', '}'])
        .len();
    let bare = core[..end].trim_end_matches([',', '.', '?', '!', ';', ':', '—', '–']);
    let mark = match edit {
        2 => ",",
        3 => ".",
        4 => "?",
        _ => "",
    };
    let out = format!("{bare}{mark}{}", &core[end..]);
    let mut gap: String = sep
        .chars()
        .filter(|c| !matches!(c, '—' | '–' | '-'))
        .collect();
    if gap.is_empty()
        && !sep.is_empty()
        && next.is_some_and(|right| !right.chars().next().is_some_and(cjk) && !bare.ends_with(cjk))
    {
        gap.push(' ');
    }
    (out, gap)
}

/// Render the surviving atoms with the pair readout's punctuation and the case
/// readout's edits.
fn render(
    atoms: &Atoms<'_>,
    logits: &[HeadLogits],
    actions: &[Action],
    pair: &PairReadout,
    decode: Decode,
) -> String {
    let kept: Vec<usize> = actions
        .iter()
        .enumerate()
        .filter_map(|(i, action)| (!action.is_delete()).then_some(i))
        .collect();
    let mut out = atoms.leading.to_owned();
    for (m, &i) in kept.iter().enumerate() {
        let atom = atoms.items[i];
        let next = kept.get(m + 1).copied();
        let right = next.unwrap_or(actions.len());
        let seam = right > i + 1;
        let mut features = [0f32; PAIR_FEATURES];
        features[..PUNCT_DIM].copy_from_slice(&logits[i].left);
        if let Some(j) = next {
            features[PUNCT_DIM..2 * PUNCT_DIM].copy_from_slice(&logits[j].right);
        }
        features[2 * PUNCT_DIM] = f32::from(u8::from(seam));
        features[2 * PUNCT_DIM + 1] = f32::from(u8::from(
            atom.core.ends_with(',')
                || atom.trailing_sep.contains(['—', '–'])
                || atom.trailing_sep.contains("--"),
        ));
        features[2 * PUNCT_DIM + 2] =
            f32::from(u8::from(atoms.items[i + 1..right].iter().any(|a| {
                a.core
                    .trim_end_matches(['"', '\'', '”', '’', ')', ']', '}'])
                    .ends_with(['.', '?', '!'])
            })));
        let mut scores: Vec<f32> = pair
            .weight
            .iter()
            .zip(&pair.bias)
            .map(|(w, b)| b + w.iter().zip(features).map(|(w, x)| w * x).sum::<f32>())
            .collect();
        let raw_punct = atom
            .core
            .trim_end_matches(['"', '\'', '”', '’', ')', ']', '}'])
            .ends_with([',', '.', '?', '!', ';', ':'])
            || atom.trailing_sep.contains(['—', '–'])
            || atom.trailing_sep.contains("--");
        // A punctuated transcript may strip or set clause punctuation only at
        // a deletion seam or where it already has some.
        for (edit, score) in scores.iter_mut().enumerate().skip(1) {
            if !((seam || raw_punct) && matches!(edit, 1..=4)) {
                *score = f32::NEG_INFINITY;
            }
        }
        let locked = surface_locked(atom.core);
        let punct = if locked {
            0
        } else {
            winner(
                &scores,
                if seam {
                    decode.min_punct_edit_prob
                } else {
                    decode.min_nonseam_punct_edit_prob
                },
            )
        };
        let case = if case_locked(atom.core) {
            0
        } else {
            let edit = winner(&logits[i].case, decode.min_case_edit_prob);
            // Leading atoms deleted from a line that began uppercase leave its
            // first survivor promoted, unless ALL_CAPS wins.
            let started_upper = m == 0
                && i > 0
                && edit != 3
                && atoms.items[0]
                    .core
                    .chars()
                    .next()
                    .is_some_and(char::is_uppercase);
            if started_upper { 1 } else { edit }
        };
        let core = casing(atom.core, case);
        let trailing = if next.is_none() && seam {
            atoms.items.last().unwrap().trailing_sep
        } else {
            atom.trailing_sep
        };
        let (core, sep) = punctuation(&core, trailing, punct, next.map(|j| atoms.items[j].core));
        out.push_str(&core);
        out.push_str(&sep);
    }
    out
}

/// A word as the safety kernel compares it: lowercased and composed, without
/// leading punctuation (but "$", "#") or trailing punctuation (but "%").
fn bare(word: &str) -> String {
    let lowered: String = word.to_lowercase().nfc().collect();
    lowered
        .trim_start_matches(|ch| !(word_char(ch) || ch == '$' || ch == '#'))
        .trim_end_matches(|ch| !(word_char(ch) || ch == '%'))
        .to_owned()
}

fn word_char(ch: char) -> bool {
    ch.is_alphabetic() || ch.is_numeric() || ch == '_'
}

/// A word as the grammars read it: quotes and brackets off both ends,
/// trailing punctuation off, lowercased.
fn norm(token: &str) -> String {
    token
        .trim_matches(|ch| "\"'()[]{}\u{201c}\u{201d}\u{2018}\u{2019}`".contains(ch))
        .trim_end_matches(|ch| ",.?!;:".contains(ch))
        .to_lowercase()
}

/// Whether a structured token must keep its punctuation exactly: CJK, code,
/// paths, flags, a number that is not a plain integer, an inner capital, a
/// dotted name.
pub fn surface_locked(word: &str) -> bool {
    word.chars().any(cjk)
        || word.contains(['。', '、', '，', '！', '？', '：', '；'])
        || word.contains(['@', '/', '\\', '_', '`', '-'])
        || word.starts_with("--")
        || word.chars().any(char::is_numeric) && !norm(word).chars().all(|c| c.is_ascii_digit())
        || word
            .chars()
            .zip(word.chars().skip(1))
            .any(|(a, b)| a.is_lowercase() && b.is_uppercase())
        || word.contains('.')
            && word
                .split('.')
                .filter(|part| part.chars().any(char::is_alphanumeric))
                .count()
                > 1
}

/// Whether a word's case must stay: structured surfaces and anything numeric.
pub fn case_locked(word: &str) -> bool {
    surface_locked(word) || word.chars().any(char::is_numeric)
}

fn protected(word: &str, terms: &[String]) -> bool {
    let as_read = bare(word).replace('’', "'");
    let named = terms.iter().any(|term| {
        let mut parts = term
            .split_whitespace()
            .filter(|part| part.chars().count() >= 2);
        parts.any(|part| bare(part) == bare(word))
    });
    named
        || case_locked(word)
        || word.chars().any(cjk)
        || word.contains('-')
        || matches!(
            as_read.as_str(),
            "no" | "not"
                | "never"
                | "none"
                | "nothing"
                | "nobody"
                | "cannot"
                | "neither"
                | "nor"
                | "without"
        )
        || as_read.ends_with("n't")
}

/// The quotative "like", with the right context that makes it a word and not a
/// filler: "she was like we should wait", never "it was like super flaky".
fn quotative(words: &[&str], i: usize) -> bool {
    const LEFT: [&str; 20] = [
        "am", "is", "are", "was", "were", "be", "been", "i'm", "he's", "she's", "it's", "we're",
        "they're", "you're", "say", "says", "said", "go", "goes", "went",
    ];
    const RIGHT: [&str; 16] = [
        "i", "we", "you", "he", "she", "they", "it", "let's", "wait", "stop", "hey", "wow", "oh",
        "what", "why", "how",
    ];
    if i == 0 || i + 1 == words.len() || norm(words[i]) != "like" {
        return false;
    }
    let left = norm(words[i - 1]).replace('’', "'");
    let right = norm(words[i + 1]).replace('’', "'");
    LEFT.contains(&left.as_str())
        && (words[i + 1].starts_with(['"', '“', '‘']) || RIGHT.contains(&right.as_str()))
}

/// A filler-tagged "I mean" that is the subject and verb of a subordinate
/// clause ("when I mean best flight"), not a discourse filler.
fn subordinate_i_mean(words: &[&str], actions: &[Action], i: usize) -> bool {
    i > 0
        && i + 1 < words.len()
        && actions[i] == Action::DeleteFiller
        && actions[i + 1] == Action::DeleteFiller
        && norm(words[i]) == "i"
        && norm(words[i + 1]) == "mean"
        && words[i - 1].ends_with(char::is_alphanumeric)
        && matches!(
            norm(words[i - 1]).as_str(),
            "when" | "whenever" | "what" | "whatever" | "if"
        )
}

/// Revert a whole proposed deletion when it would lose a protected atom; a
/// structurally paired reparandum and cue may correct, a lone filler may not.
/// An all-deletion line is restored. Only vetoes: nothing is added or moved.
pub fn enforce_safety(words: &[&str], actions: &mut [Action], paired: &[bool], terms: &[String]) {
    let mut start = 0;
    while start < actions.len() {
        if !actions[start].is_delete() {
            start += 1;
            continue;
        }
        let end = (start..actions.len())
            .find(|&i| !actions[i].is_delete())
            .unwrap_or(actions.len());
        // The run may end in a filler bridge repeated after it ("can't we [uh] can't we"):
        // only the repeated prefix is exempt.
        let repeat_end = (start + 1..=end).rev().find(|&split| {
            let n = split - start;
            end + n <= words.len()
                && actions[split..end]
                    .iter()
                    .all(|a| *a == Action::DeleteFiller)
                && actions[end..end + n].iter().all(|a| !a.is_delete())
                && words[start..split]
                    .iter()
                    .zip(&words[end..end + n])
                    .all(|(a, b)| !norm(a).is_empty() && norm(a) == norm(b))
                && !(n == 1 && matches!(norm(words[start]).as_str(), "no" | "not" | "never"))
        });
        let veto = (start..end).any(|i| {
            quotative(words, i) && actions[i] == Action::DeleteFiller
                || !paired[i]
                    && !repeat_end.is_some_and(|end| i < end)
                    && protected(words[i], terms)
        });
        if veto {
            actions[start..end].fill(Action::Keep);
        } else {
            let mut i = start;
            while i < end {
                if subordinate_i_mean(words, actions, i) {
                    actions[i..i + 2].fill(Action::Keep);
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
        start = end;
    }
    if actions.iter().all(|action| action.is_delete()) {
        actions.fill(Action::Keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rebuilt(atoms: &Atoms) -> String {
        std::iter::once(atoms.leading)
            .chain(atoms.items.iter().flat_map(|a| [a.core, a.trailing_sep]))
            .collect()
    }

    #[test]
    fn atoms_split_scripts_dashes_and_code_losslessly() {
        let cases: &[(&str, &[&str])] = &[
            ("So—um—the", &["So", "um", "the"]),
            (
                "嗯，useState很好。",
                &["嗯", "，", "useState", "很", "好", "。"],
            ),
            ("a--um–b", &["a", "um", "b"]),
            ("--no-verify follow-up", &["--no-verify", "follow-up"]),
            (
                "https://x.test/a--b?q=中 a@b.test",
                &["https://x.test/a--b?q=中", "a@b.test"],
            ),
            ("  “hello,”\tworld!  ", &["“hello,”", "world!"]),
        ];
        for (text, expected) in cases {
            let atoms = Atoms::new(text);
            assert_eq!(
                atoms.items.iter().map(|a| a.core).collect::<Vec<_>>(),
                *expected
            );
            assert_eq!(rebuilt(&atoms), *text);
        }
        // Every scalar survives a round trip.
        for ch in (0..=0x10ffff).filter_map(char::from_u32) {
            let text = format!(" \t甲{ch}—x--{ch}\n");
            assert_eq!(rebuilt(&Atoms::new(&text)), text);
        }
    }

    #[test]
    fn model_words_keep_the_core_and_the_separator_without_its_whitespace() {
        let atoms = Atoms::new("  hello,  world! ");
        assert_eq!(atoms.model_words(), ["hello,", "world!"]);
    }

    #[test]
    fn the_action_crf_allows_only_structural_transitions() {
        let crf = action_crf(&Crf::zeros(), 0.0);
        for (begin, inside, end) in [(4, 5, 6), (8, 9, 10), (11, 12, 13)] {
            let mut emissions = vec![[0.; ACTION_STATES]; 3];
            emissions[0][begin] = 20.;
            emissions[1][inside] = 20.;
            emissions[2][0] = 10.;
            assert_eq!(crf.viterbi(&emissions), [begin, inside, end]);
            assert_eq!(crf.end[begin], NEG);
            assert_eq!(crf.end[inside], NEG);
        }
        assert_eq!(crf.start[13], NEG);
        for (i, row) in crf.trans.iter().enumerate() {
            assert_eq!(row[13].is_finite(), matches!(i, 11 | 12));
        }
        assert!(!action_allowed(0, 5), "a filler needs its begin");
        assert!(
            !action_allowed(1, 5),
            "an opener continues only as an opener"
        );
        assert!(action_allowed(1, 2));
        assert!(action_allowed(1, 3), "an opener may start another segment");
    }

    #[test]
    fn keep_bias_is_subtracted_once_per_deletion_start() {
        let crf = action_crf(&Crf::zeros(), 0.7);
        let emissions: Vec<[f32; ACTION_STATES]> = (0..3)
            .map(|t| std::array::from_fn(|j| ((t * 17 + j * 7) % 23) as f32 / 7.))
            .collect();
        let score = |path: &[usize]| {
            crf.start[path[0]]
                + crf.end[path[2]]
                + (0..3)
                    .map(|t| f64::from(emissions[t][path[t]]))
                    .sum::<f64>()
                + (1..3).map(|t| crf.trans[path[t - 1]][path[t]]).sum::<f64>()
        };
        let mut best = NEG;
        for a in 0..ACTION_STATES {
            for b in 0..ACTION_STATES {
                for c in 0..ACTION_STATES {
                    best = best.max(score(&[a, b, c]));
                }
            }
        }
        assert!((score(&crf.viterbi(&emissions)) - best).abs() < 1e-9);
        assert_eq!(crf.trans[0][4], -0.7);
        assert_eq!(crf.trans[4][5], 0.0);
        assert_eq!(crf.trans[5][6], 0.0);
    }

    #[test]
    fn the_span_gate_uses_the_joint_posterior_not_token_marginals() {
        let crf = Crf::<2>::new(&[0., 0.], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).unwrap();
        let emissions = [[0., 0.5], [0., 0.5], [5., 0.]];
        // Each token's marginal is ~.622, the joint of both ~.387: a .5 gate
        // keeps neither, a .38 gate keeps both.
        assert_eq!(crf.viterbi(&emissions), [1, 1, 0]);
        assert_eq!(crf.gated(&emissions, 0.5), [0, 0, 0]);
        assert_eq!(crf.gated(&emissions, 0.38), [1, 1, 0]);
    }

    #[test]
    fn a_crf_refuses_the_wrong_shape_and_non_finite_weights() {
        assert!(Crf::<2>::new(&[0.], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).is_err());
        assert!(Crf::<2>::new(&[0., 0.], &[0., 0.], &[vec![0., 0.]]).is_err());
        assert!(Crf::<2>::new(&[0., f64::NAN], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).is_err());
        assert!(Crf::<2>::new(&[0., 0.], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).is_ok());
    }

    fn runtime() -> CleanupRuntime {
        let mut weight = vec![vec![0f32; PAIR_FEATURES]; PUNCT_CLASSES];
        // A period wins when the right neighbour is followed by nothing and
        // the left atom already ends like a sentence.
        weight[3][0] = 1.0;
        CleanupRuntime {
            action: Crf::zeros(),
            pair: PairReadout::new(&weight, &[0.; PUNCT_CLASSES]).unwrap(),
            decode: Decode::default(),
        }
    }

    fn logits(count: usize) -> Vec<HeadLogits> {
        vec![HeadLogits::default(); count]
    }

    /// Every atom kept and every edit class at its raw default.
    fn keep(count: usize) -> Vec<HeadLogits> {
        (0..count)
            .map(|_| {
                let mut row = HeadLogits::default();
                row.action[0] = 20.;
                row.case[0] = 20.;
                row
            })
            .collect()
    }

    #[test]
    fn all_keep_is_byte_identical() {
        let mut runtime = runtime();
        runtime.pair = PairReadout::new(
            &vec![vec![0.; PAIR_FEATURES]; PUNCT_CLASSES],
            &[20.; PUNCT_CLASSES],
        )
        .unwrap();
        for text in [
            "  So—um—the “useState”\t",
            "中文 and English。",
            "--no-verify  https://x.test/a--b",
            "“hi,” she said.",
        ] {
            let atoms = Atoms::new(text);
            assert_eq!(runtime.decode(&atoms, &keep(atoms.items.len()), &[]), text);
        }
    }

    #[test]
    fn a_surviving_pair_strips_only_a_deletion_seam_and_keeps_code() {
        let atoms = Atoms::new("We can, uh, ship");
        let mut rows = keep(4);
        rows[2].action[0] = 0.;
        rows[2].action[3] = 20.;
        let mut runtime = runtime();
        let mut bias = [0f32; PUNCT_CLASSES];
        bias[1] = 20.;
        runtime.pair =
            PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; PUNCT_CLASSES], &bias).unwrap();
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "We can ship");

        // A locked surface keeps its punctuation and case, whatever the readout says.
        let atoms = Atoms::new("useState uh, works");
        let mut rows = keep(3);
        rows[1].action[0] = 0.;
        rows[1].action[3] = 20.;
        rows[0].case[0] = 0.;
        rows[0].case[3] = 20.;
        let mut bias = [0f32; PUNCT_CLASSES];
        bias[3] = 20.;
        runtime.pair =
            PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; PUNCT_CLASSES], &bias).unwrap();
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "useState works");
    }

    #[test]
    fn a_protected_atom_restores_the_whole_deletion() {
        let atoms = Atoms::new("I useState now");
        let mut rows = keep(3);
        rows[0].action = [0.; ACTION_STATES];
        rows[0].action[8] = 20.; // B_RESTART
        rows[1].action = [0.; ACTION_STATES];
        rows[1].action[10] = 20.; // E_RESTART
        assert_eq!(runtime().decode(&atoms, &rows, &[]), "I useState now");
    }

    #[test]
    fn a_tail_keeps_its_separator_and_only_clause_marks_are_editable() {
        let atoms = Atoms::new("Ship it, uh.  ");
        let mut rows = keep(3);
        rows[2].action = [0.; ACTION_STATES];
        rows[2].action[3] = 20.;
        let mut runtime = runtime();
        let mut bias = [0f32; PUNCT_CLASSES];
        bias[3] = 20.;
        runtime.pair =
            PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; PUNCT_CLASSES], &bias).unwrap();
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "Ship it.  ");
        // A colon is not an allowed edit on a punctuated transcript.
        let mut bias = [0f32; PUNCT_CLASSES];
        bias[6] = 40.;
        runtime.pair =
            PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; PUNCT_CLASSES], &bias).unwrap();
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "Ship it,  ");
    }

    #[test]
    fn a_plain_line_keeps_every_atom_and_its_whitespace() {
        let atoms = Atoms::new("  hello world  ");
        let out = runtime().decode(&atoms, &logits(2), &[]);
        assert_eq!(out, "  hello world  ");
    }

    #[test]
    fn a_filler_is_deleted_and_the_pair_between_survivors_scores_punctuation() {
        let mut runtime = runtime();
        let atoms = Atoms::new("So um the end");
        let mut rows = logits(4);
        rows[1].action[3] = 30.0; // S_FILLER on "um"
        // The pair after "So" is a seam: a period is allowed there.
        runtime.pair = PairReadout::new(
            &{
                let mut weight = vec![vec![0f32; PAIR_FEATURES]; PUNCT_CLASSES];
                weight[3][2 * PUNCT_DIM] = 1.0;
                weight
            },
            &[0.; PUNCT_CLASSES],
        )
        .unwrap();
        runtime.decode.min_punct_edit_prob = 0.0;
        let out = runtime.decode(&atoms, &rows, &[]);
        assert_eq!(out, "So. the end");
    }

    #[test]
    fn a_protected_word_the_model_would_delete_stays() {
        let atoms = Atoms::new("we can without keys ship");
        let mut rows = logits(5);
        rows[2].action[3] = 30.0; // S_FILLER on "without"
        let out = runtime().decode(&atoms, &rows, &[]);
        assert!(out.contains("without"), "{out}");
        // A term given by the user is protected too, in any case.
        let atoms = Atoms::new("we can kubernetes ship");
        let mut rows = logits(4);
        rows[2].action[3] = 30.0;
        let out = runtime().decode(&atoms, &rows, &["Kubernetes".into()]);
        assert!(out.contains("kubernetes"), "{out}");
    }

    #[test]
    fn a_line_all_deleted_is_restored() {
        let atoms = Atoms::new("um uh");
        let mut rows = logits(2);
        rows[0].action[3] = 30.0;
        rows[1].action[3] = 30.0;
        assert_eq!(runtime().decode(&atoms, &rows, &[]), "um uh");
    }

    #[test]
    fn case_edits_change_only_what_they_name() {
        assert_eq!(casing("useState", 1), "UseState");
        assert_eq!(casing("IPhone", 2), "iPhone");
        assert_eq!(casing("“hello”", 1), "“hello”");
        assert_eq!(casing("ship it", 3), "SHIP IT");
        assert_eq!(casing("", 1), "");
        assert_eq!(casing("same", 0), "same");
    }

    #[test]
    fn punctuation_edits_strip_set_and_respace() {
        assert_eq!(
            punctuation("can,”", " ", 1, Some("ship")),
            ("can”".into(), " ".into())
        );
        assert_eq!(
            punctuation("So", "—", 1, Some("the")),
            ("So".into(), " ".into())
        );
        assert_eq!(
            punctuation("So", "—", 0, Some("the")),
            ("So".into(), "—".into())
        );
        // CJK neighbours keep the separator tight.
        assert_eq!(
            punctuation("好", " ", 1, Some("。")),
            ("好".into(), " ".into())
        );
        assert_eq!(
            punctuation("好", " ", 3, Some("。")),
            ("好.".into(), " ".into())
        );
    }

    #[test]
    fn locked_surfaces_keep_their_punctuation_and_case() {
        for word in [
            "--no-verify",
            "useState",
            "x@y.test",
            "https://x.test",
            "main.rs",
            "a_b",
        ] {
            assert!(surface_locked(word), "{word}");
        }
        assert!(!surface_locked("hello"));
        assert!(case_locked("v2"));
        assert!(!case_locked("hello"));
    }

    #[test]
    fn the_quotative_like_and_the_subordinate_i_mean_are_words() {
        for (text, keep) in [
            ("she was like we should wait", true),
            ("it was like super flaky", false),
        ] {
            let words: Vec<_> = text.split_whitespace().collect();
            let mut actions = vec![Action::Keep; words.len()];
            actions[2] = Action::DeleteFiller;
            enforce_safety(&words, &mut actions, &vec![false; words.len()], &[]);
            assert_eq!(actions[2] == Action::Keep, keep, "{text}");
        }
        let words = ["when", "I", "mean", "best", "flight"];
        let mut actions = [
            Action::Keep,
            Action::DeleteFiller,
            Action::DeleteFiller,
            Action::Keep,
            Action::Keep,
        ];
        enforce_safety(&words, &mut actions, &[false; 5], &[]);
        assert_eq!(
            actions,
            [
                Action::Keep,
                Action::Keep,
                Action::Keep,
                Action::Keep,
                Action::Keep
            ]
        );
    }

    #[test]
    fn a_path_whose_posteriors_cannot_be_computed_keeps_everything() {
        let crf = Crf::<2>::new(&[0., 0.], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).unwrap();
        let impossible = [[f32::NEG_INFINITY; 2]];
        assert_eq!(crf.gated(&impossible, 0.5), [0]);
    }

    #[test]
    fn an_exact_repeated_prefix_through_a_filler_bridge_is_exempt() {
        let words = ["can't", "we", "uh", "can't", "we", "ship"];
        let mut actions = [
            Action::DeleteRestart,
            Action::DeleteRestart,
            Action::DeleteFiller,
            Action::Keep,
            Action::Keep,
            Action::Keep,
        ];
        enforce_safety(&words, &mut actions, &[false; 6], &[]);
        assert!(actions[0].is_delete() && actions[1].is_delete());
        // A number in the bridge is not exempt.
        let words = ["can't", "we", "15", "can't", "we", "ship"];
        let mut actions = [
            Action::DeleteRestart,
            Action::DeleteRestart,
            Action::DeleteFiller,
            Action::Keep,
            Action::Keep,
            Action::Keep,
        ];
        enforce_safety(&words, &mut actions, &[false; 6], &[]);
        assert_eq!(actions, [Action::Keep; 6]);
    }

    #[test]
    fn a_multiword_protected_term_protects_each_of_its_words() {
        let terms = ["São Paulo".into()];
        let words = ["fui", "a", "São", "Paulo"];
        let mut actions = [
            Action::Keep,
            Action::Keep,
            Action::DeleteFiller,
            Action::Keep,
        ];
        enforce_safety(&words, &mut actions, &[false; 4], &terms);
        assert_eq!(actions[2], Action::Keep);
        // A one-letter part protects nothing.
        let terms = ["A B".into()];
        let mut actions = [Action::Keep, Action::DeleteFiller];
        enforce_safety(&["x", "B"], &mut actions, &[false; 2], &terms);
        assert_eq!(actions[1], Action::DeleteFiller);
    }

    #[test]
    fn every_state_maps_to_its_action() {
        let expected = [
            Action::Keep,
            Action::DeleteOpener,
            Action::DeleteOpener,
            Action::DeleteFiller,
            Action::DeleteFiller,
            Action::DeleteFiller,
            Action::DeleteFiller,
            Action::DeleteRestart,
            Action::DeleteRestart,
            Action::DeleteRestart,
            Action::DeleteRestart,
            Action::DeleteCorrection,
            Action::DeleteCorrection,
            Action::DeleteCorrection,
            Action::DeleteCorrection,
        ];
        for (state, action) in expected.into_iter().enumerate() {
            assert_eq!(super::action(state), action, "state {state}");
        }
    }

    #[test]
    fn no_atoms_and_no_emissions_decode_to_nothing() {
        let crf = Crf::<2>::new(&[0., 0.], &[0., 0.], &[vec![0., 0.], vec![0., 0.]]).unwrap();
        assert!(crf.viterbi(&[]).is_empty());
        assert!(crf.gated(&[], 0.5).is_empty());
        let atoms = Atoms::new("   ");
        assert_eq!(runtime().decode(&atoms, &[], &[]), "   ");
    }

    #[test]
    fn an_opener_is_only_reachable_when_its_deletion_is_allowed() {
        let atoms = Atoms::new("so hello");
        let mut rows = logits(2);
        rows[0].action[1] = 30.0; // B_OPENER
        let mut runtime = runtime();
        runtime.decode.delete_openers = false;
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "so hello");
        runtime.decode.delete_openers = true;
        // The opener is now the best path.
        assert_eq!(runtime.decode(&atoms, &rows, &[]), "hello");
    }

    #[test]
    fn punctuation_writes_each_clause_mark() {
        let next = Some("next");
        assert_eq!(punctuation("x", " ", 2, next).0, "x,");
        assert_eq!(punctuation("x", " ", 3, next).0, "x.");
        assert_eq!(punctuation("x", " ", 4, next).0, "x?");
        assert_eq!(punctuation("x,", " ", 1, next).0, "x");
    }

    #[test]
    fn the_quotative_like_reads_its_context() {
        let case = |text: &str, i: usize| {
            let words: Vec<_> = text.split_whitespace().collect();
            quotative(&words, i)
        };
        assert!(case("she was like we should wait", 2));
        assert!(case("they go like \"no way\"", 2));
        assert!(!case("it was like super flaky", 2));
        assert!(!case("was like", 1));
        assert!(!case("she was unlike we", 2));
    }

    #[test]
    fn a_pair_readout_refuses_the_wrong_shape_and_non_finite_weights() {
        assert!(PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; 9], &[0.; 9]).is_ok());
        assert!(PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; 8], &[0.; 9]).is_err());
        assert!(PairReadout::new(&vec![vec![0.; 130]; 9], &[0.; 9]).is_err());
        let mut bias = [0.; 9];
        bias[0] = f32::INFINITY;
        assert!(PairReadout::new(&vec![vec![0.; PAIR_FEATURES]; 9], &bias).is_err());
    }
}
