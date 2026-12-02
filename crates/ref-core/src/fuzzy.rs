//! Tiny case-insensitive fuzzy matcher for the command palette (no dependency).

/// Score `haystack` against `query`; `None` when any whitespace-separated term is not a subsequence.
/// Terms may match in any order. Higher is better: word starts and consecutive runs earn bonuses,
/// gaps cost points. An empty query matches everything with score 0.
pub fn score(query: &str, haystack: &str) -> Option<i32> {
    let hay: Vec<char> = haystack.chars().flat_map(char::to_lowercase).collect();
    let mut total = 0;
    for term in query.split_whitespace() {
        let term: Vec<char> = term.chars().flat_map(char::to_lowercase).collect();
        total += term_score(&term, &hay)?;
    }
    Some(total)
}

fn is_word_start(hay: &[char], i: usize) -> bool {
    i == 0 || !hay[i - 1].is_alphanumeric()
}

fn term_score(term: &[char], hay: &[char]) -> Option<i32> {
    let mut score = 0;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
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
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn matching_rules() {
        assert!(score("width equal", "Equal width").is_some(), "term order is free");
        assert_eq!(score("EQUAL", "equal width"), score("equal", "EQUAL WIDTH"), "case-insensitive");
        assert!(score("wi", "Equal width") > score("id", "Equal width"), "word start beats mid-word");
        assert_eq!(score("xyz", "Equal width"), None);
        assert_eq!(score("", "anything"), Some(0));
        assert_eq!(score("ab ba", "ab"), None, "every term must match");
    }
}
