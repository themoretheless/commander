//! Pure fuzzy subsequence matching and ranking. No egui types, so the scorer
//! and the ranker are unit-tested directly. Shared by the command palette and,
//! later, the quick-filter and quick-jump.

/// The result of matching a query against a candidate: a relevance score and
/// the half-open char-index ranges of the matched characters (for highlight).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MatchScore {
    pub score: i32,
    pub matched_ranges: Vec<(usize, usize)>,
}

const MATCH_BASE: i32 = 1;
const START_BONUS: i32 = 10;
const BOUNDARY_BONUS: i32 = 8;
const CAMEL_BONUS: i32 = 7;
const CONSECUTIVE_BONUS: i32 = 5;
const GAP_PENALTY: i32 = 1;
const LEADING_PENALTY: i32 = 1;

/// Above this many (query x candidate) cells, `score` keeps the greedy
/// alignment instead of searching for the best one.
const MAX_ALIGNMENT_CELLS: usize = 1 << 16;

const fn is_separator(c: char) -> bool {
    matches!(c, '/' | '\\' | '_' | '-' | ' ' | '.')
}

/// Case-fold one char for matching. Full Unicode lowercase (so `ФАЙЛ` matches
/// `файл` and `É` matches `é`), keeping one char per char so matched indices
/// still line up with the candidate.
pub fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

pub fn fold_case(character: char, case_sensitive: bool) -> char {
    if case_sensitive {
        character
    } else {
        fold(character)
    }
}

/// Whether `query` is a case-insensitive subsequence of `candidate`. An empty
/// (or whitespace-only) query matches everything.
#[cfg(test)]
pub fn is_match(query: &str, candidate: &str) -> bool {
    is_match_case(query, candidate, false)
}

pub fn is_match_case(query: &str, candidate: &str, case_sensitive: bool) -> bool {
    is_folded_subsequence(
        query.trim().chars().map(|c| fold_case(c, case_sensitive)),
        candidate,
        case_sensitive,
    )
}

/// Whether the already case-folded `pattern` is a subsequence of `candidate`.
/// Allocates nothing and computes no score, for filters that run over every
/// entry.
pub fn is_folded_subsequence(
    pattern: impl Iterator<Item = char>,
    candidate: &str,
    case_sensitive: bool,
) -> bool {
    let mut pattern = pattern.peekable();
    if pattern.peek().is_none() {
        return true;
    }
    for c in candidate.chars() {
        match pattern.peek() {
            Some(&expected) => {
                if fold_case(c, case_sensitive) == expected {
                    pattern.next();
                }
            }
            None => return true,
        }
    }
    pattern.peek().is_none()
}

/// Score `candidate` against `query` with a case-insensitive subsequence match.
/// Returns `None` when `query` is not a subsequence of `candidate`. An empty
/// query matches everything with score 0 (so ranking keeps the input order).
///
/// Bonuses reward consecutive runs, matches at word starts (index 0 or after a
/// separator) and camelCase humps, while gaps and a later first match are
/// penalised, so "fb" ranks "foo/bar" above "fabricate".
pub fn score(query: &str, candidate: &str) -> Option<MatchScore> {
    score_case(query, candidate, false)
}

pub fn score_case(query: &str, candidate: &str, case_sensitive: bool) -> Option<MatchScore> {
    let q: Vec<char> = query
        .trim()
        .chars()
        .map(|c| fold_case(c, case_sensitive))
        .collect();
    if q.is_empty() {
        return Some(MatchScore {
            score: 0,
            matched_ranges: Vec::new(),
        });
    }
    // Long candidates (file contents in content search, up to 16 MB) only
    // ever get the greedy alignment: score it in one pass instead of
    // collecting the text into two `Vec<char>` copies (4 bytes per char each).
    if candidate.len() > MAX_ALIGNMENT_CELLS / q.len()
        && q.len().saturating_mul(candidate.chars().count()) > MAX_ALIGNMENT_CELLS
    {
        return greedy_score(&q, candidate, case_sensitive);
    }
    let cand: Vec<char> = candidate.chars().collect();
    let folded: Vec<char> = cand.iter().map(|&c| fold_case(c, case_sensitive)).collect();

    // Greedy left-to-right subsequence match: a cheap rejection test, and the
    // alignment used when the candidate is too long for the full search.
    let mut qi = 0;
    let mut greedy: Vec<usize> = Vec::with_capacity(q.len());
    for (i, &c) in folded.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            greedy.push(i);
            qi += 1;
        }
    }
    if qi != q.len() {
        return None;
    }
    let matched = if q.len() * cand.len() <= MAX_ALIGNMENT_CELLS {
        best_alignment(&q, &cand, &folded)
    } else {
        greedy
    };

    let mut total = -(matched[0] as i32) * LEADING_PENALTY;
    let mut prev: Option<usize> = None;
    for &p in &matched {
        total += position_bonus(&cand, p);
        if let Some(pp) = prev {
            total += transition(pp, p);
        }
        prev = Some(p);
    }

    Some(MatchScore {
        score: total,
        matched_ranges: merge_ranges(&matched),
    })
}

/// The greedy (leftmost) alignment's score, computed in one streaming pass
/// over `candidate` with the same bonuses and penalties as `score`.
fn greedy_score(q: &[char], candidate: &str, case_sensitive: bool) -> Option<MatchScore> {
    let mut matched = Vec::with_capacity(q.len());
    let mut total = 0;
    let mut before = None;
    for (index, c) in candidate.chars().enumerate() {
        let Some(&wanted) = q.get(matched.len()) else {
            break;
        };
        if fold_case(c, case_sensitive) == wanted {
            total += char_bonus(before, c);
            match matched.last() {
                Some(&previous) => total += transition(previous, index),
                None => total -= index as i32 * LEADING_PENALTY,
            }
            matched.push(index);
        }
        before = Some(c);
    }
    (matched.len() == q.len()).then(|| MatchScore {
        score: total,
        matched_ranges: merge_ranges(&matched),
    })
}

/// Merge adjacent matched indices into half-open ranges.
fn merge_ranges(matched: &[usize]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &p in matched {
        match ranges.last_mut() {
            Some(last) if last.1 == p => last.1 = p + 1,
            _ => ranges.push((p, p + 1)),
        }
    }
    ranges
}

/// Score for matching a query char at candidate index `p`, ignoring gaps.
fn position_bonus(cand: &[char], p: usize) -> i32 {
    char_bonus(p.checked_sub(1).map(|before| cand[before]), cand[p])
}

/// Score for matching `c`, given the candidate char just before it (`None`
/// at the start of the candidate).
fn char_bonus(before: Option<char>, c: char) -> i32 {
    let mut bonus = MATCH_BASE;
    match before {
        None => bonus += START_BONUS,
        Some(before) if is_separator(before) => bonus += BOUNDARY_BONUS,
        Some(before) if c.is_uppercase() && before.is_lowercase() => bonus += CAMEL_BONUS,
        Some(_) => {}
    }
    bonus
}

/// Score for moving from a match at `pp` to the next one at `p`.
const fn transition(pp: usize, p: usize) -> i32 {
    if p == pp + 1 {
        CONSECUTIVE_BONUS
    } else {
        -((p - pp - 1) as i32) * GAP_PENALTY
    }
}

/// The highest-scoring placement of `q` in `folded` (which must contain it as
/// a subsequence), so `fb` on `fab/foo_bar` takes the word starts f@0 b@8
/// rather than the leftmost b@2. Dynamic programming over (query index,
/// candidate index); ties keep the leftmost placement.
fn best_alignment(q: &[char], cand: &[char], folded: &[char]) -> Vec<usize> {
    let n = folded.len();
    let mut best: Vec<Option<i32>> = vec![None; q.len() * n];
    let mut parent = vec![0_usize; q.len() * n];
    for p in 0..n {
        if folded[p] == q[0] {
            best[p] = Some(position_bonus(cand, p) - p as i32 * LEADING_PENALTY);
        }
    }
    for i in 1..q.len() {
        let (done, rest) = best.split_at_mut(i * n);
        let prev = &done[(i - 1) * n..];
        let row = &mut rest[..n];
        // Best `prev[pp] + pp * GAP_PENALTY` over pp <= p - 2: the gap
        // penalty is linear, so a running maximum covers every gapped pp.
        let mut gapped: Option<(i32, usize)> = None;
        for p in i..n {
            if p >= 2
                && let Some(v) = prev[p - 2]
            {
                let v = v + (p - 2) as i32 * GAP_PENALTY;
                if gapped.is_none_or(|(b, _)| v > b) {
                    gapped = Some((v, p - 2));
                }
            }
            if folded[p] != q[i] {
                continue;
            }
            let mut pick = prev[p - 1].map(|v| (v + transition(p - 1, p), p - 1));
            if let Some((v, pp)) = gapped {
                let v = v - (p - 1) as i32 * GAP_PENALTY;
                if pick.is_none_or(|(b, _)| v > b) {
                    pick = Some((v, pp));
                }
            }
            if let Some((v, pp)) = pick {
                row[p] = Some(v + position_bonus(cand, p));
                parent[i * n + p] = pp;
            }
        }
    }
    let last = (q.len() - 1) * n;
    let mut end = None;
    for p in 0..n {
        if let Some(v) = best[last + p]
            && end.is_none_or(|(b, _)| v > b)
        {
            end = Some((v, p));
        }
    }
    let (_, mut p) = end.expect("caller checked that q is a subsequence");
    let mut matched = vec![p; q.len()];
    for i in (1..q.len()).rev() {
        p = parent[i * n + p];
        matched[i - 1] = p;
    }
    matched
}

#[derive(Clone, Copy)]
enum ExcerptCondition {
    Contains,
    WholeWord,
    Prefix,
    Suffix,
    Entire,
}

impl ExcerptCondition {
    fn parse(term: &str) -> Option<(Self, &str, bool)> {
        let exclusion = term.strip_prefix('!').filter(|value| !value.is_empty());
        let term = exclusion.unwrap_or(term);
        let (condition, value) = if let Some(value) = term.strip_prefix('^') {
            match strip_excerpt_suffix(value, '$') {
                Some(value) => (Self::Entire, value),
                None => (Self::Prefix, value),
            }
        } else if let Some(value) = term.strip_prefix('\'') {
            match strip_excerpt_suffix(value, '\'').filter(|phrase| !phrase.is_empty()) {
                Some(phrase) => (Self::WholeWord, phrase),
                _ => (Self::Contains, exclusion.unwrap_or(value)),
            }
        } else if let Some(value) = strip_excerpt_suffix(term, '$') {
            (Self::Suffix, value)
        } else if exclusion.is_some() {
            (Self::Contains, term)
        } else {
            return None;
        };
        if value.is_empty() {
            return exclusion.map(|value| (Self::Contains, value, true));
        }
        Some((condition, value, exclusion.is_some()))
    }

    fn matches(self, text: &str, term: &str) -> bool {
        match self {
            Self::Contains => text.contains(term),
            Self::WholeWord => contains_whole_word(text, term),
            Self::Prefix => text.starts_with(term),
            Self::Suffix => text.ends_with(term),
            Self::Entire => text == term,
        }
    }
}

fn strip_excerpt_suffix(term: &str, suffix: char) -> Option<&str> {
    let value = term.strip_suffix(suffix)?;
    let escapes = value
        .bytes()
        .rev()
        .take_while(|&byte| byte == b'\\')
        .count();
    (escapes % 2 == 0).then_some(value)
}

fn contains_whole_word(text: &str, term: &str) -> bool {
    use regex_syntax::is_word_character;

    let Some(first) = term.chars().next() else {
        return false;
    };
    let starts_with_word = is_word_character(first);
    let ends_with_word = term.chars().next_back().is_some_and(is_word_character);
    let mut offset = 0;
    while let Some(index) = text[offset..].find(term) {
        let start = offset + index;
        let end = start + term.len();
        let left_is_word = text[..start]
            .chars()
            .next_back()
            .is_some_and(is_word_character);
        let right_is_word = text[end..].chars().next().is_some_and(is_word_character);
        if left_is_word != starts_with_word && right_is_word != ends_with_word {
            return true;
        }
        // A rejected occurrence can overlap the next one.
        offset = start + first.len_utf8();
    }
    false
}

fn excerpt_terms(query: &str) -> impl Iterator<Item = &str> {
    let mut escaped = false;
    query
        .split(move |character: char| {
            let separator = character.is_whitespace() && !escaped;
            escaped = character == '\\' && !escaped;
            separator
        })
        .filter(|term| !term.is_empty())
}

fn unescape_excerpt_term(term: &str) -> String {
    let mut chars = term.chars().peekable();
    let mut output = String::with_capacity(term.len());
    while let Some(character) = chars.next() {
        if character == '\\'
            && chars.peek().is_some_and(|next| {
                next.is_whitespace() || matches!(next, '\\' | '|' | '!' | '^' | '$' | '\'')
            })
        {
            output.extend(chars.next());
        } else {
            output.push(character);
        }
    }
    output
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ExcerptCase {
    Ignore,
    #[default]
    Smart,
    Match,
}

impl ExcerptCase {
    pub(crate) fn sensitive(self, term: &str) -> bool {
        self == Self::Match || (self == Self::Smart && term.chars().any(char::is_uppercase))
    }
}

fn excerpt_filter(query: &str, case: ExcerptCase) -> impl Fn(&str) -> bool + '_ {
    let mut positive = Vec::new();
    let mut conditions = Vec::new();
    for term in excerpt_terms(query) {
        if let Some((condition, term, inverted)) = ExcerptCondition::parse(term) {
            let term = unescape_excerpt_term(term);
            let sensitive = case.sensitive(&term);
            let term = if sensitive { term } else { term.to_lowercase() };
            conditions.push((condition, term, sensitive, inverted));
        } else {
            positive.push(term);
        }
    }
    let positive = if conditions.is_empty() {
        unescape_excerpt_term(query)
    } else {
        positive
            .into_iter()
            .map(unescape_excerpt_term)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let sensitive = case.sensitive(&positive);
    let fold_excerpts = conditions.iter().any(|(_, _, sensitive, _)| !sensitive);
    move |excerpt| {
        if !is_match_case(&positive, excerpt, sensitive) {
            return false;
        }
        let folded = fold_excerpts.then(|| excerpt.to_lowercase());
        conditions
            .iter()
            .all(|(condition, term, sensitive, inverted)| {
                let text = if *sensitive {
                    excerpt
                } else {
                    folded.as_deref().unwrap_or(excerpt)
                };
                condition.matches(text, term) != *inverted
            })
    }
}

fn excerpt_alternatives(query: &str) -> Option<Vec<Vec<&str>>> {
    let mut groups: Vec<Vec<&str>> = Vec::new();
    let mut join_next = false;
    let mut has_alternatives = false;
    for term in excerpt_terms(query) {
        if term == "|" {
            if join_next || groups.is_empty() {
                return None;
            }
            has_alternatives = true;
            join_next = true;
        } else if join_next {
            groups.last_mut()?.push(term);
            join_next = false;
        } else {
            groups.push(vec![term]);
        }
    }
    (has_alternatives && !join_next).then_some(groups)
}

/// Compile a literal or extended filter for search-result excerpts.
pub(crate) fn compile_excerpt_filter(
    query: &str,
    case: ExcerptCase,
    literal: bool,
) -> impl Fn(&str) -> bool + '_ {
    let sensitive = case.sensitive(query);
    let phrase = literal.then(|| {
        if sensitive {
            query.to_owned()
        } else {
            query.to_lowercase()
        }
    });
    let groups = if literal {
        Vec::new()
    } else {
        excerpt_alternatives(query).unwrap_or_else(|| vec![vec![query]])
    };
    let groups: Vec<Vec<_>> = groups
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|term| excerpt_filter(term, case))
                .collect()
        })
        .collect();
    move |excerpt| {
        if let Some(phrase) = &phrase {
            return if sensitive {
                excerpt.contains(phrase)
            } else {
                excerpt.to_lowercase().contains(phrase)
            };
        }
        groups
            .iter()
            .all(|group| group.iter().any(|filter| filter(excerpt)))
    }
}

#[cfg(test)]
mod tests {
    fn compile_excerpt_filter(query: &str) -> impl Fn(&str) -> bool + '_ {
        super::compile_excerpt_filter(query, ExcerptCase::Smart, false)
    }

    #[test]
    fn ignore_case_applies_to_fuzzy_terms_anchors_and_exclusions() {
        let query = "ЁЖ ^START !'DRAFT'";
        assert!(!compile_excerpt_filter(query)("start ёж"));
        let filter = super::compile_excerpt_filter(query, ExcerptCase::Ignore, false);
        assert!(filter("start ёж"));
        assert!(!filter("start ёж draft"));
        assert!(!filter("before start ёж"));
        let strict = super::compile_excerpt_filter("^start ёж !'draft'", ExcerptCase::Match, false);
        assert!(strict("start ёж DRAFT"));
        assert!(!strict("start ЁЖ DRAFT"));
        assert!(!strict("START ёж DRAFT"));
        assert!(!strict("start ёж draft"));
    }
    #[test]
    fn literal_excerpt_filter_treats_syntax_and_spaces_as_text() {
        let filter = super::compile_excerpt_filter(r"!ЁЖ | ^path\$", ExcerptCase::Ignore, true);
        assert!(filter(r"log: !ёж | ^path\$ failed"));
        assert!(!filter(r"!ёж|^path\$"));
        assert!(!filter(r"!ёж | ^path$"));
        let strict = super::compile_excerpt_filter("error", ExcerptCase::Match, true);
        assert!(strict("error_count"));
        assert!(!strict("ERROR_COUNT"));
    }
    #[test]
    fn escaped_excerpt_operators_match_literal_punctuation() {
        let filter = compile_excerpt_filter(r"^\!total\$$");
        assert!(filter("!total$"));
        assert!(!filter("!total"));
        assert!(!filter("!total$ more"));
        assert!(compile_excerpt_filter(r"'name\'")("name'"));
        assert!(!compile_excerpt_filter(r"'name\'")("name"));
        assert!(compile_excerpt_filter(r"\!draft \^start price\$")(
            "!draft ^start price$"
        ));
        assert!(!compile_excerpt_filter(r"\!draft")("draft"));
        assert!(compile_excerpt_filter(r"path\\$")(r"a path\"));
        assert!(!compile_excerpt_filter(r"path\\$")(r"a path\ tail"));
    }

    #[test]
    fn whole_word_excerpt_filter_handles_unicode_and_overlapping_phrases() {
        let word = compile_excerpt_filter("'ёж'");
        assert!(word("(ЁЖ)"));
        assert!(!word("_ёж ёжик ёж\u{0301}"));
        assert!(!compile_excerpt_filter("'ЁЖ'")("ёж"));
        let phrase = compile_excerpt_filter(r"'a\ a'");
        assert!(phrase("xa a a"));
        assert!(!phrase("xa a ax"));
        assert!(compile_excerpt_filter("'ёж")("ёжик"));
        let exclusion = compile_excerpt_filter("!'ёж'");
        assert!(!exclusion("(ЁЖ)"));
        assert!(exclusion("_ёж ёжик ёж\u{0301}"));
        assert!(compile_excerpt_filter("!'ЁЖ'")("ёж"));
        assert!(!compile_excerpt_filter(r"!'a\ a' | ^keep")("xa a a"));
        assert!(compile_excerpt_filter(r"!'a\ a' | ^keep")("keep a a"));
        assert!(!compile_excerpt_filter(r"!\'ёж\'")("'ёж'"));
        assert!(compile_excerpt_filter(r"!\'ёж\'")("ёж"));
    }

    #[test]
    fn excerpt_tokenization_keeps_escaped_spaces_and_pipes() {
        assert_eq!(
            excerpt_terms(r"foo\ bar \\ baz").collect::<Vec<_>>(),
            [r"foo\ bar", r"\\", "baz"]
        );
        assert_eq!(unescape_excerpt_term(r"a\ b\|c\\d"), r"a b|c\d");
    }

    use super::*;

    fn sc(q: &str, c: &str) -> i32 {
        score(q, c).expect("should match").score
    }

    #[test]
    fn case_sensitive_fuzzy_matching_preserves_short_and_streaming_alignment() {
        assert!(score_case("ÉB", "ÉchoBeta", true).is_some());
        assert!(score_case("ÉB", "échoBeta", true).is_none());
        assert!(score_case("ÉB", "échoBeta", false).is_some());
        assert!(!is_match_case("AB", "aB", true));
        let candidate = format!("A{}B", "x".repeat(MAX_ALIGNMENT_CELLS));
        let matched = score_case("AB", &candidate, true).unwrap();
        assert_eq!(
            matched.matched_ranges,
            [(0, 1), (candidate.len() - 1, candidate.len())]
        );
        assert!(score_case("Ab", &candidate, true).is_none());
        assert!(score_case("Ab", &candidate, false).is_some());
    }

    #[test]
    fn long_candidates_score_the_greedy_alignment_in_one_pass() {
        // Past MAX_ALIGNMENT_CELLS: greedy alignment, scored by streaming.
        let long = format!("{}/Foo", "x".repeat(70_000));
        let matched = score("fo", &long).unwrap();
        // F after '/' (boundary) then a consecutive o, minus the lead-in.
        assert_eq!(
            matched.score,
            -70_001 + (MATCH_BASE + BOUNDARY_BONUS) + MATCH_BASE + CONSECUTIVE_BONUS
        );
        assert_eq!(matched.matched_ranges, vec![(70_001, 70_003)]);
        assert!(score("fz", &long).is_none());

        // Where greedy and best alignment agree, both paths score the same.
        for (q, c) in [
            ("fb", "foo/bar"),
            ("fb", "fooBar"),
            ("ab", "a-x-b"),
            ("ф", "Файл"),
        ] {
            let folded: Vec<char> = q.chars().map(fold).collect();
            assert_eq!(greedy_score(&folded, c, false), score(q, c), "{q} in {c}");
        }
    }

    #[test]
    fn fb_ranks_foo_bar_above_fabricate() {
        assert!(sc("fb", "foo/bar") > sc("fb", "fabricate"));
    }

    #[test]
    fn is_match_agrees_with_score_existence() {
        for (q, c) in [
            ("scn", "scanner.rs"),
            ("fb", "foo/bar"),
            ("", "anything"),
            ("  ", "x"),
            ("xyz", "abc"),
            ("Cargo", "cargo.toml"),
            ("zzz", "zz"),
        ] {
            assert_eq!(
                is_match(q, c),
                score(q, c).is_some(),
                "is_match disagreed with score for ({q:?}, {c:?})"
            );
        }
        assert!(is_match("scn", "scanner.rs"));
        assert!(!is_match("xyz", "abc"));
    }

    #[test]
    fn non_subsequence_returns_none() {
        assert!(score("xyz", "abc").is_none());
        assert!(score("abc", "ab").is_none()); // query longer than any subsequence
    }

    #[test]
    fn empty_query_matches_with_zero_score() {
        let m = score("", "anything").unwrap();
        assert_eq!(m.score, 0);
        assert!(m.matched_ranges.is_empty());
        // Whitespace-only query is treated as empty.
        assert_eq!(score("   ", "x").unwrap().score, 0);
    }

    #[test]
    fn matched_ranges_cover_matched_chars_merged() {
        // "foobar": f@0, b@3 -> ranges [(0,1),(3,4)].
        let m = score("fb", "foobar").unwrap();
        assert_eq!(m.matched_ranges, vec![(0, 1), (3, 4)]);
        // Consecutive matches merge into one range.
        let m2 = score("foo", "foobar").unwrap();
        assert_eq!(m2.matched_ranges, vec![(0, 3)]);
    }

    #[test]
    fn consecutive_beats_scattered() {
        assert!(sc("ab", "abc") > sc("ab", "axb"));
    }

    #[test]
    fn word_start_beats_mid_word() {
        // 'c' at a word start scores higher than 'c' buried mid-word.
        assert!(sc("c", "cat") > sc("c", "arc"));
        assert!(sc("p", "go/path") > sc("p", "depth"));
    }

    #[test]
    fn folding_covers_non_ascii_letters() {
        assert!(is_match("док", "Документы"));
        assert!(is_match("ФАЙЛ", "файл.txt"));
        assert!(is_match("é", "Éclair"));
        let m = score("ФАЙЛ", "мой файл").unwrap();
        assert_eq!(m.matched_ranges, vec![(4, 8)]);
    }

    #[test]
    fn best_alignment_prefers_word_starts_over_leftmost() {
        // Greedy f@0 b@2 scores 11; f@0 b@8 (after '_') scores 13.
        let m = score("fb", "fab/foo_bar").unwrap();
        assert_eq!(m.score, 13);
        assert_eq!(m.matched_ranges, vec![(0, 1), (8, 9)]);
    }

    #[test]
    fn camel_hump_is_a_boundary() {
        // "sb" matches the S and B humps of "SwapBack".
        let m = score("sb", "SwapBack").unwrap();
        assert_eq!(m.matched_ranges, vec![(0, 1), (4, 5)]);
        assert!(m.score > 0);
    }
}
