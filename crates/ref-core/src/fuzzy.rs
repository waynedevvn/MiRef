//! Tiny case-insensitive fuzzy matcher for the command palette (no dependency).

/// Score `haystack` against `query`; `None` when any whitespace-separated term is not a subsequence.
/// Terms may match in any order. Higher is better: word starts and consecutive runs earn bonuses,
/// gaps cost points. An empty query matches everything with score 0.
pub fn score(query: &str, haystack: &str) -> Option<i32> {
    matches(query, haystack).map(|(score, _)| score)
}

/// Like [`score`], plus the matched character ranges of `haystack` (`start..end` in chars, sorted and
/// merged) so the palette can highlight them.
pub fn matches(query: &str, haystack: &str) -> Option<(i32, Vec<(usize, usize)>)> {
    // Lowercasing can grow a char (`İ`), so remember which original char each lowered char came from.
    let mut hay = Vec::new();
    let mut owner = Vec::new();
    for (i, c) in haystack.chars().enumerate() {
        for low in c.to_lowercase() {
            hay.push(low);
            owner.push(i);
        }
    }
    let mut total = 0;
    let mut hits: Vec<usize> = Vec::new();
    for term in query.split_whitespace() {
        let term: Vec<char> = term.chars().flat_map(char::to_lowercase).collect();
        let (score, found) = term_score(&term, &hay)?;
        total += score;
        hits.extend(found.into_iter().map(|i| owner[i]));
    }
    hits.sort_unstable();
    hits.dedup();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for i in hits {
        match spans.last_mut() {
            Some((_, end)) if *end == i => *end = i + 1,
            _ => spans.push((i, i + 1)),
        }
    }
    Some((total, spans))
}

fn is_word_start(hay: &[char], i: usize) -> bool {
    i == 0 || !hay[i - 1].is_alphanumeric()
}

fn term_score(term: &[char], hay: &[char]) -> Option<(i32, Vec<usize>)> {
    let mut score = 0;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
    let mut found_at = Vec::with_capacity(term.len());
    for &c in term {
        let found = (pos..hay.len()).find(|&i| hay[i] == c)?;
        score += 10;
        if is_word_start(hay, found) {
            score += 15;
        }
        match prev {
            Some(p) if found == p + 1 => score += 8,
            Some(p) => score -= (found - p - 1).min(10) as i32,
            None => score -= found.min(10) as i32,
        }
        prev = Some(found);
        pos = found + 1;
        found_at.push(found);
    }
    Some((score, found_at))
}

#[cfg(test)]
mod tests {
    use super::{matches, score};

    #[test]
    fn matching_rules() {
        assert!(score("width equal", "Equal width").is_some(), "term order is free");
        assert_eq!(score("EQUAL", "equal width"), score("equal", "EQUAL WIDTH"), "case-insensitive");
        assert!(score("wi", "Equal width") > score("id", "Equal width"), "word start beats mid-word");
        assert_eq!(score("xyz", "Equal width"), None);
        assert_eq!(score("", "anything"), Some(0));
        assert_eq!(score("ab ba", "ab"), None, "every term must match");
    }

    #[test]
    fn match_spans_merge_and_map_to_original_chars() {
        assert_eq!(matches("eq wid", "Equal width").unwrap().1, vec![(0, 2), (6, 9)]);
        assert_eq!(matches("", "Equal width").unwrap().1, vec![]);
        // `İ` lowercases to two chars; spans still index the original string.
        assert_eq!(matches("x", "İx").unwrap().1, vec![(1, 2)]);
        assert_eq!(matches("ж", "Сжать").unwrap().1, vec![(1, 2)]);
    }
}
