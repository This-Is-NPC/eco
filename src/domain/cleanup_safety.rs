//! The permanent vetoes a cleaned line is checked against, whatever cleaned
//! it: a candidate that loses what the raw line said is refused and the raw
//! line kept.

use crate::domain::replacements::word;

/// Why a candidate is refused: what it lost or what it added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VetoReason {
    /// The candidate is empty while the raw line was not.
    Empty,
    /// The candidate is much longer than the raw line: the model went on talking.
    Expanded,
    /// The candidate opens with a conversational preamble, not the utterance.
    Preamble,
    /// A negation of the raw line is gone.
    Negation(String),
    /// A number of the raw line is gone or changed.
    Number(String),
    /// A URL, email, path, flag or code identifier of the raw line is gone.
    Token(String),
    /// A protected term of the raw line is gone.
    Protected(String),
}

impl std::fmt::Display for VetoReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "the cleaned line is empty"),
            Self::Expanded => write!(f, "the cleaned line is much longer than what was said"),
            Self::Preamble => write!(f, "the cleaned line starts with a preamble"),
            Self::Negation(form) => write!(f, "the cleaned line loses the negation {form:?}"),
            Self::Number(token) => write!(f, "the cleaned line loses the number {token:?}"),
            Self::Token(token) => write!(f, "the cleaned line loses {token:?}"),
            Self::Protected(term) => write!(f, "the cleaned line loses the term {term:?}"),
        }
    }
}

/// What the vetoes decided: the candidate to keep, or why the raw line stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupDecision {
    Accept(String),
    Veto(VetoReason),
}

/// The negations that must survive cleaning, one group each: a group stands
/// when any of its forms does, so "not" may become "n't" and back.
const NEGATIONS: &[&[&str]] = &[
    &["not", "n't"],
    &["no", "nothing", "nobody", "none", "nowhere", "cannot"],
    &["never"],
    &["without"],
    &["neither"],
    &["nor"],
    &["não", "nao"],
    &["nunca"],
    &["jamais"],
    &["sem"],
    &["nem"],
    &["nenhum", "nenhuma"],
    &["ない", "無い"],
    &["ません"],
    &["ず"],
];

/// Whether `form` stands in `text`: whole for a word, anywhere for a Japanese
/// form (its writing has no spaces) or the contraction `n't`.
fn holds(text: &str, form: &str) -> bool {
    let text = text.to_lowercase();
    if form == "n't" || form.chars().any(japanese) {
        // まず ("first") holds ず but is no negation.
        return match form {
            "ず" => text
                .match_indices('ず')
                .any(|(at, _)| !text[..at].ends_with('ま')),
            _ => text.contains(form),
        };
    }
    text.match_indices(form).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + form.len()..].chars().next();
        before.is_none_or(|c| !word(c)) && after.is_none_or(|c| !word(c))
    })
}

fn japanese(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

/// The numeric tokens of `text`: a run that starts at a digit, takes the
/// letters stuck before it (`v2`) and goes on over digits and the separators
/// between them (`3.14`, `10:30`, `2024-01-01`).
fn numeric_tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let mut start = at;
        while start > 0 && chars[start - 1].is_ascii_alphabetic() {
            start -= 1;
        }
        let mut end = at + 1;
        while end < chars.len() {
            let c = chars[end];
            let joined = c.is_ascii_digit()
                || (matches!(c, '.' | ',' | ':' | '/' | '-' | '_' | '+' | '%')
                    && chars.get(end + 1).is_some_and(char::is_ascii_digit));
            if !joined {
                break;
            }
            end += 1;
        }
        tokens.push(chars[start..end].iter().collect());
        at = end;
    }
    tokens
}

/// Whether `token` stands in `candidate`, not inside a longer word. Only the
/// ASCII letters and digits a number is written with join it: `第2章` holds `2`.
fn contains_token(candidate: &str, token: &str) -> bool {
    let edge = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let starts = token.chars().next().is_some_and(edge);
    let ends = token.chars().last().is_some_and(edge);
    candidate.match_indices(token).any(|(at, _)| {
        let before = candidate[..at].chars().next_back();
        let after = candidate[at + token.len()..].chars().next();
        !(starts && before.is_some_and(edge)) && !(ends && after.is_some_and(edge))
    })
}

/// The tokens of `text` that cleaning must write exactly: URLs, emails, file
/// paths, command-line flags and code identifiers.
fn structured_tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|chunk| {
            let chunk = chunk.trim_start_matches(|c: char| "([{<\"'“‘".contains(c));
            chunk.trim_end_matches(|c: char| ")]}>\"'“”‘’.,;!?".contains(c))
        })
        .filter(|token| !token.is_empty() && structured(token))
        .map(String::from)
        .collect()
}

fn structured(token: &str) -> bool {
    let has = |s: &str| token.contains(s);
    has("://")
        || (has("@") && has("."))
        || token.starts_with('/')
        || token.starts_with("~/")
        || token.starts_with("./")
        || token.starts_with("../")
        || (has("/") && has("."))
        || (token.starts_with('-')
            && token
                .trim_start_matches('-')
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric()))
        || (has("_") && token.chars().any(char::is_alphabetic))
        || camel(token)
        || has("::")
        || has("()")
        || has("=>")
        || has("#")
}

/// Whether `token` joins a lower-case letter to an upper-case one: `camelCase`.
fn camel(token: &str) -> bool {
    let mut before = None;
    for c in token.chars() {
        if before.is_some_and(char::is_lowercase) && c.is_uppercase() {
            return true;
        }
        before = Some(c);
    }
    false
}

/// The first line of `candidate` when it is a conversational opener rather
/// than the utterance: "Here is the cleaned text:" and its like.
fn preamble(candidate: &str) -> bool {
    const OPENERS: [&str; 11] = [
        "here is",
        "here's",
        "the cleaned",
        "cleaned text",
        "aqui está",
        "o texto limpo",
        "texto limpo",
        "segue o texto",
        "以下が",
        "以下は",
        "整理したテキスト",
    ];
    let first = candidate
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let opens = OPENERS.iter().any(|opener| first.starts_with(opener));
    opens && (candidate.lines().count() > 1 || first.contains(':') || first.contains('：'))
}

fn veto(reason: VetoReason) -> CleanupDecision {
    CleanupDecision::Veto(reason)
}

/// Check `candidate`, a cleaner's rewrite of `raw`, against the permanent
/// vetoes: it may not be empty, go on talking, or lose a negation, a number, a
/// URL, email, path, flag, code identifier or one of the `protected` terms the
/// raw line held. Accepted, it is the candidate trimmed; vetoed, the caller
/// keeps `raw`.
pub fn verify(raw: &str, candidate: &str, protected: &[String]) -> CleanupDecision {
    if raw.trim().is_empty() {
        return CleanupDecision::Accept(raw.to_string());
    }
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return veto(VetoReason::Empty);
    }
    if preamble(candidate) {
        return veto(VetoReason::Preamble);
    }
    if candidate.chars().count() > raw.chars().count() * 2 + 10 {
        return veto(VetoReason::Expanded);
    }
    for group in NEGATIONS {
        let said = group.iter().any(|form| holds(raw, form));
        let kept = group.iter().any(|form| holds(candidate, form));
        if said && !kept {
            return veto(VetoReason::Negation((*group[0]).to_string()));
        }
    }
    for token in numeric_tokens(raw) {
        if !contains_token(candidate, &token) {
            return veto(VetoReason::Number(token));
        }
    }
    for token in structured_tokens(raw) {
        if !candidate.contains(&token) {
            return veto(VetoReason::Token(token));
        }
    }
    let (raw_lower, candidate_lower) = (raw.to_lowercase(), candidate.to_lowercase());
    for term in protected {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        if raw_lower.contains(&lower) && !candidate_lower.contains(&lower) {
            return veto(VetoReason::Protected(trimmed.to_string()));
        }
    }
    CleanupDecision::Accept(candidate.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(raw: &str, candidate: &str) -> String {
        match verify(raw, candidate, &[]) {
            CleanupDecision::Accept(text) => text,
            CleanupDecision::Veto(reason) => panic!("{raw:?} -> {candidate:?} vetoed: {reason}"),
        }
    }

    fn vetoed(raw: &str, candidate: &str) -> VetoReason {
        match verify(raw, candidate, &[]) {
            CleanupDecision::Veto(reason) => reason,
            CleanupDecision::Accept(text) => {
                panic!("{raw:?} -> {candidate:?} accepted as {text:?}")
            }
        }
    }

    #[test]
    fn a_faithful_cleanup_is_accepted() {
        assert_eq!(
            accepted(
                "  entäo, hmm, eu acho que a gente deve... deve ir  ",
                "Então, eu acho que a gente deve ir."
            ),
            "Então, eu acho que a gente deve ir."
        );
        assert_eq!(
            accepted("hello hello world", "Hello, world."),
            "Hello, world."
        );
        // An empty raw line has nothing to lose.
        assert_eq!(accepted("  ", "anything"), "  ");
    }

    #[test]
    fn an_empty_candidate_keeps_a_line_that_said_something() {
        for candidate in ["", "   ", "\n"] {
            assert_eq!(vetoed("Bom dia.", candidate), VetoReason::Empty);
        }
    }

    #[test]
    fn a_candidate_that_goes_on_talking_is_vetoed() {
        assert_eq!(
            vetoed(
                "Qual é o prazo?",
                "The deadline is Friday, because the team agreed."
            ),
            VetoReason::Expanded
        );
        assert_eq!(
            vetoed("oi", "Here is the cleaned text: Olá."),
            VetoReason::Preamble
        );
        assert_eq!(
            vetoed("Bom dia.", "Aqui está o texto limpo:\nBom dia."),
            VetoReason::Preamble
        );
        assert_eq!(
            vetoed("おはよう。", "以下が整理したテキストです：おはよう。"),
            VetoReason::Preamble
        );
        // A line that itself opens with a colon phrase is not mistaken.
        assert_eq!(
            accepted("Nota: reunião amanhã.", "Nota: reunião amanhã."),
            "Nota: reunião amanhã."
        );
    }

    #[test]
    fn a_negation_is_never_dropped() {
        for (raw, candidate) in [
            ("I do not agree.", "I agree."),
            ("I don't agree.", "I agree."),
            ("There is no deadline.", "There is a deadline."),
            ("He never called.", "He called."),
            ("It works without a key.", "It works with a key."),
            ("Neither one works.", "One works."),
            ("Não vou enviar.", "Vou enviar."),
            ("Eu nao sei.", "Eu sei."),
            ("Nunca testei isso.", "Testei isso."),
            ("Jamais aceitaria.", "Aceitaria."),
            ("Sem dúvida.", "Dúvida."),
            ("Nem ele veio.", "Ele veio."),
            ("行きません。", "行きます。"),
            ("食べない。", "食べる。"),
            ("確認せずに送った。", "確認して送った。"),
        ] {
            assert!(
                matches!(vetoed(raw, candidate), VetoReason::Negation(_)),
                "{raw:?} -> {candidate:?}"
            );
        }
        // The same negation in another form is kept, and so is one written twice.
        assert_eq!(
            accepted("I do not agree.", "I don't agree."),
            "I don't agree."
        );
        assert_eq!(
            accepted("I don't agree.", "I do not agree."),
            "I do not agree."
        );
        assert_eq!(accepted("Não, não vou.", "Não vou."), "Não vou.");
        // まず is not a negation.
        assert_eq!(
            accepted("まず確認します。", "Primeiro, confirmo."),
            "Primeiro, confirmo."
        );
    }

    #[test]
    fn a_number_is_never_dropped_or_changed() {
        for (raw, candidate) in [
            ("São 42 reais.", "São reais."),
            ("São 42 reais.", "São 142 reais."),
            ("O pi é 3.14.", "O pi é 3,14."),
            ("Às 10:30.", "Mais tarde."),
            ("A versão v2.1 saiu.", "A versão saiu."),
            ("Em 2024-01-01 começou.", "Começou."),
            ("第2章を読んだ。", "読んだ。"),
            ("Custa 1,5 mil.", "Custa mil."),
        ] {
            assert!(
                matches!(vetoed(raw, candidate), VetoReason::Number(_)),
                "{raw:?} -> {candidate:?}"
            );
        }
        assert_eq!(accepted("São 42 reais.", "São R$ 42."), "São R$ 42.");
        assert_eq!(accepted("Às 10:30.", "Às 10:30."), "Às 10:30.");
        assert_eq!(
            accepted("第2章を読んだ。", "第2章を読みました。"),
            "第2章を読みました。"
        );
        // 42 inside 142 does not count.
        assert!(matches!(vetoed("42.", "142."), VetoReason::Number(_)));
    }

    #[test]
    fn structured_tokens_are_never_dropped() {
        for (raw, candidate) in [
            ("Veja https://eco.dev/docs.", "Veja depois."),
            ("Escreva para ana@eco.dev.", "Escreva para a Ana."),
            ("Abra src/main.rs.", "Abra o arquivo."),
            ("Rode /usr/bin/eco --verbose.", "Rode o eco."),
            ("Use --dry-run.", "Use sem executar."),
            ("O eco_window fechou.", "O eco fechou."),
            ("Chame parseConfig().", "Chame a função."),
            ("O namespace std::vector.", "O vetor."),
            ("A issue #42.", "A issue 42."),
        ] {
            assert!(
                matches!(vetoed(raw, candidate), VetoReason::Token(_)),
                "{raw:?} -> {candidate:?}"
            );
        }
        // Punctuation around them may change; ordinary slashes are not paths.
        assert_eq!(
            accepted(
                "(https://eco.dev/docs), e/ou depois.",
                "Veja https://eco.dev/docs, e ou depois."
            ),
            "Veja https://eco.dev/docs, e ou depois."
        );
        assert_eq!(accepted("src/main.rs", "src/main.rs."), "src/main.rs.");
    }

    #[test]
    fn protected_terms_are_kept_in_any_case() {
        let terms = vec![
            "Kubernetes".to_string(),
            "São Paulo".to_string(),
            "ACME".to_string(),
        ];
        let kept = |raw: &str, candidate: &str| match verify(raw, candidate, &terms) {
            CleanupDecision::Accept(_) => true,
            CleanupDecision::Veto(_) => false,
        };
        assert!(kept("Subi no kubernetes.", "Subi no Kubernetes."));
        assert!(kept("Fui a São Paulo.", "Fui a São Paulo."));
        assert!(!kept("Subi no Kubernetes.", "Subi no cluster."));
        assert!(!kept("Fui a São Paulo ontem.", "Fui lá ontem."));
        assert!(!kept("A ACME fechou.", "A empresa fechou."));
        // A term the raw line did not hold is not required.
        assert!(kept("Bom dia.", "Bom dia."));
        let reason = match verify("A ACME fechou.", "A empresa fechou.", &terms) {
            CleanupDecision::Veto(reason) => reason,
            CleanupDecision::Accept(_) => unreachable!(),
        };
        assert_eq!(reason, VetoReason::Protected("ACME".into()));
        assert!(reason.to_string().contains("ACME"));
    }

    #[test]
    fn japanese_and_accents_survive_a_faithful_cleanup() {
        assert_eq!(
            accepted(
                "えーと、会議は、会議は10時に始まります。",
                "会議は10時に始まります。"
            ),
            "会議は10時に始まります。"
        );
        assert_eq!(
            accepted("ação, coração", "Ação, coração."),
            "Ação, coração."
        );
        assert!(matches!(
            vetoed("会議は10時に始まります。", "会議は始まります。"),
            VetoReason::Number(_)
        ));
    }
}
