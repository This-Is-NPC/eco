//! What transcription is biased toward: the user's glossary and the names of
//! the people they have named.

use std::collections::HashSet;

/// The glossary followed by the people's names, trimmed, without empties or
/// repeats (compared without case), each kept as it was first written.
pub fn merged(glossary: &[String], people: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    glossary
        .iter()
        .chain(people)
        .filter_map(|term| {
            let term = term.trim();
            (!term.is_empty() && seen.insert(term.to_lowercase())).then(|| term.to_string())
        })
        .collect()
}

/// The terms a provider takes, in order: at most `count`, each at most `chars`
/// characters, their characters together at most `total`. A term over a limit
/// is left out, never cut, so what is sent is always whole and within bounds.
pub fn capped(terms: &[String], count: usize, chars: usize, total: usize) -> Vec<&str> {
    let mut kept = Vec::new();
    let mut used = 0;
    for term in terms {
        if kept.len() == count {
            break;
        }
        let length = term.chars().count();
        if length > chars || used + length > total {
            continue;
        }
        used += length;
        kept.push(term.as_str());
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(terms: &[&str]) -> Vec<String> {
        terms.iter().map(|term| (*term).to_string()).collect()
    }

    #[test]
    fn the_glossary_comes_first_then_the_people_without_repeats() {
        assert_eq!(
            merged(
                &list(&["Kubernetes", " Acme ", "", "ana"]),
                &list(&["Ana", "KUBERNETES", "Bruno"]),
            ),
            ["Kubernetes", "Acme", "ana", "Bruno"]
        );
        assert_eq!(merged(&[], &[]), Vec::<String>::new());
    }

    #[test]
    fn a_cap_keeps_whole_terms_within_each_limit() {
        let terms = list(&["one", "two", "three", "four"]);
        assert_eq!(capped(&terms, 2, 10, 100), ["one", "two"]);
        assert_eq!(capped(&terms, 10, 3, 100), ["one", "two"]);
        assert_eq!(capped(&terms, 10, 10, 8), ["one", "two"]);
        // An over-long term is skipped, and the ones after it still fit.
        assert_eq!(capped(&terms, 10, 10, 6), ["one", "two"]);
        assert_eq!(capped(&terms, 10, 10, 10), ["one", "two", "four"]);
        assert_eq!(capped(&[], 10, 10, 10), Vec::<&str>::new());
    }
}
