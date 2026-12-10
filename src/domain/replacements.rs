//! Deterministic rewrites of finalized transcription text.

use std::borrow::Cow;

/// One replacement: the text a transcription often mishears, the text to write
/// instead, and how to match it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub from: String,
    pub to: String,
    /// Match `from` as written; otherwise any case matches.
    pub case_sensitive: bool,
    /// Match only whole words, never inside a longer one.
    pub whole_word: bool,
}

/// A character that makes a word: a letter or digit of any script, or `_`.
pub(crate) fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `start..end` of `text` stands whole: no word character joins it on
/// a side where it begins or ends with one.
fn whole(text: &str, start: usize, end: usize) -> bool {
    let begins = text[start..].chars().next().is_some_and(word);
    let ends = text[..end].chars().next_back().is_some_and(word);
    !(begins && text[..start].chars().next_back().is_some_and(word))
        && !(ends && text[end..].chars().next().is_some_and(word))
}

/// The end of `from` matched at the start of `text`, character for character.
fn exact(from: &str, text: &str) -> Option<usize> {
    let mut want = from.chars();
    for (offset, heard) in text.char_indices() {
        if want.next()? != heard {
            return None;
        }
        if want.as_str().is_empty() {
            return Some(offset + heard.len_utf8());
        }
    }
    None
}

/// The end of `from` matched at the start of `text`, whatever the case: each
/// character of the text, lowercased, against `from`'s lowercased characters.
/// A text character that lowercases to several characters matches only when
/// all of them do, so a match never ends inside one.
fn folded(from: &str, text: &str) -> Option<usize> {
    let mut want = from.chars().flat_map(char::to_lowercase).peekable();
    for (offset, heard) in text.char_indices() {
        for lower in heard.to_lowercase() {
            if want.next()? != lower {
                return None;
            }
        }
        if want.peek().is_none() {
            return Some(offset + heard.len_utf8());
        }
    }
    None
}

/// Where `rule` matches at `at` of `text`, its end, when it stands whole if it must.
fn matched(rule: &Rule, text: &str, at: usize) -> Option<usize> {
    if rule.from.is_empty() {
        return None;
    }
    let rest = &text[at..];
    let end = at
        + match rule.case_sensitive {
            true => exact(&rule.from, rest)?,
            false => folded(&rule.from, rest)?,
        };
    (!rule.whole_word || whole(text, at, end)).then_some(end)
}

/// Apply `rules` to `text` in one pass: at each place the first rule that
/// matches wins, and scanning goes on after what it wrote, so no rule ever
/// matches inside its own replacement or another's. With no rules, the text is
/// returned as it came.
pub fn apply<'a>(rules: &[Rule], text: &'a str) -> Cow<'a, str> {
    if rules.is_empty() || text.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut out: Option<String> = None;
    // Bytes of `text` before `at` already in `out`, written or copied.
    let mut copied = 0;
    let mut at = 0;
    while at < text.len() {
        let hit = rules.iter().find_map(|rule| {
            let end = matched(rule, text, at)?;
            Some((end, rule.to.as_str()))
        });
        match hit {
            Some((end, to)) => {
                let out = out.get_or_insert_with(String::new);
                out.push_str(&text[copied..at]);
                out.push_str(to);
                copied = end;
                at = end;
            }
            None => at += text[at..].chars().next().map_or(0, char::len_utf8),
        }
    }
    match out {
        Some(mut out) => {
            out.push_str(&text[copied..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(from: &str, to: &str) -> Rule {
        Rule {
            from: from.into(),
            to: to.into(),
            case_sensitive: false,
            whole_word: true,
        }
    }

    fn loose(from: &str, to: &str) -> Rule {
        Rule {
            whole_word: false,
            ..rule(from, to)
        }
    }

    #[test]
    fn a_whole_word_is_never_matched_inside_a_longer_one() {
        let rules = [rule("eco", "ECO")];
        assert_eq!(apply(&rules, "economy"), "economy");
        assert_eq!(apply(&rules, "ecossistema"), "ecossistema");
        assert_eq!(apply(&rules, "o eco chegou"), "o ECO chegou");
        assert_eq!(apply(&rules, "eco, eco!"), "ECO, ECO!");
        // The underscore makes a word too, so it joins the word around it.
        assert_eq!(apply(&rules, "_eco_"), "_eco_");
        // A rule that itself starts or ends with a mark only checks the side
        // that begins or ends with a word character.
        assert_eq!(
            apply(&[rule("(eco)", "[eco]")], "o (eco) chegou"),
            "o [eco] chegou"
        );
        assert_eq!(
            apply(&[rule("São Paulo,", "São Paulo;")], "Vi São Paulo, ontem"),
            "Vi São Paulo; ontem"
        );
    }

    #[test]
    fn accented_words_keep_their_boundaries() {
        let rules = [rule("são", "SAO")];
        assert_eq!(apply(&rules, "sãozinha"), "sãozinha");
        assert_eq!(apply(&rules, "São Paulo"), "SAO Paulo");
        assert_eq!(apply(&rules, "elas são boas"), "elas SAO boas");
    }

    #[test]
    fn a_rule_may_match_inside_words_when_it_need_not_stand_whole() {
        let rules = [loose("えこ", "エコ")];
        assert_eq!(apply(&rules, "えこさん"), "エコさん");
        assert_eq!(apply(&rules, "これはえこです"), "これはエコです");
        // Whole-word matching is on by default, and Japanese has no spaces.
        assert_eq!(apply(&[rule("東京", "Tokyo")], "東京都"), "東京都");
        assert_eq!(apply(&[loose("東京", "Tokyo")], "東京都"), "Tokyo都");
    }

    #[test]
    fn case_is_matched_exactly_only_when_asked() {
        let any = [rule("eco", "x")];
        assert_eq!(apply(&any, "Eco ECO eco"), "x x x");
        let exact = [Rule {
            case_sensitive: true,
            ..rule("eco", "x")
        }];
        assert_eq!(apply(&exact, "Eco ECO eco"), "Eco ECO x");
    }

    #[test]
    fn a_character_that_changes_length_when_lowercased_matches_whole() {
        // İ lowercases to i and a combining dot: a rule of "i" alone does not
        // match half of it, and the rule of the two characters does.
        assert_eq!(apply(&[loose("i", "x")], "İstanbul"), "İstanbul");
        assert_eq!(apply(&[loose("i\u{307}", "x")], "İstanbul"), "xstanbul");
        // ß stays itself lowercased: its capital matches it, "ss" does not.
        assert_eq!(apply(&[loose("ß", "ss")], "ẞ"), "ss");
        assert_eq!(apply(&[loose("ss", "ß")], "ẞ"), "ẞ");
        assert_eq!(apply(&[loose("ß", "ss")], "SS"), "SS");
    }

    #[test]
    fn every_rule_applies_once_in_order_without_cascading() {
        let chained = [rule("A", "B"), rule("B", "C")];
        assert_eq!(apply(&chained, "A"), "B");
        assert_eq!(apply(&chained, "A B"), "B C");
        // A rule never matches inside what it wrote itself.
        let growing = [rule("eco", "eco app")];
        assert_eq!(apply(&growing, "eco eco"), "eco app eco app");
        // Nor what an earlier rule wrote.
        let rules = [rule("foo", "bar"), rule("bar", "baz")];
        assert_eq!(apply(&rules, "foo bar"), "bar baz");
    }

    #[test]
    fn the_first_rule_at_the_earliest_place_wins() {
        // The earliest match, not the first rule, comes first.
        let rules = [rule("b", "B"), rule("a", "A")];
        assert_eq!(apply(&rules, "a b"), "A B");
        // At one place, the rule configured first wins.
        let rules = [loose("ab", "X"), loose("a", "Y")];
        assert_eq!(apply(&rules, "ab"), "X");
        let rules = [loose("a", "Y"), loose("ab", "X")];
        assert_eq!(apply(&rules, "ab"), "Yb");
        // A whole-word rule that fails its boundary lets the next one try.
        let rules = [rule("a", "Y"), loose("a", "y")];
        assert_eq!(apply(&rules, "ab"), "yb");
    }

    #[test]
    fn a_rule_that_fails_its_boundary_lets_the_next_try() {
        let rules = [rule("eco", "whole"), loose("eco", "part")];
        assert_eq!(apply(&rules, "economy"), "partnomy");
        assert_eq!(apply(&rules, "eco"), "whole");
    }

    #[test]
    fn no_rules_or_no_text_leaves_it_as_it_was() {
        let rules = [rule("a", "b")];
        assert!(matches!(apply(&[], "a"), Cow::Borrowed("a")));
        assert!(matches!(apply(&rules, ""), Cow::Borrowed("")));
        assert!(matches!(apply(&rules, "b"), Cow::Borrowed("b")));
        assert!(matches!(apply(&rules, "a"), Cow::Owned(_)));
        // An empty rule matches nothing, whatever the text.
        assert!(matches!(
            apply(&[rule("", "x")], "abc"),
            Cow::Borrowed("abc")
        ));
        // A rule may rewrite to nothing; what lies between matches is kept.
        assert_eq!(apply(&[rule("hm", "")], "hm hm"), " ");
    }
}
