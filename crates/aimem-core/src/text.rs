//! Language-agnostic text utilities: lightweight stemming, bounded Damerau-Levenshtein
//! typo distance, noise-token filtering, and clause chunking for semantic scoring.

/// Produce a secondary stem/prefix for inflected word forms without project/domain dictionaries.
pub(crate) fn stem_prefix(word: &str) -> Option<String> {
    let lower = word.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let len = chars.len();
    if len < 5 {
        return None;
    }
    if !lower.is_ascii() {
        let keep = (len * 3 / 4).max(4);
        if keep < len {
            return Some(chars[..keep].iter().collect());
        }
        return None;
    }
    for suffix in [
        "ation", "ings", "ment", "tion", "ies", "ied", "ing", "ed", "es", "ly", "er", "or", "s",
    ] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            if stem.len() >= 4 {
                if matches!(suffix, "ies" | "ied") {
                    return Some(stem.to_string());
                }
                return Some(stem.to_string());
            }
        }
    }
    None
}

/// Bounded optimal string alignment (Damerau-Levenshtein) distance with adjacent transpositions.
/// Returns `Some(d)` when `d <= max_dist`, otherwise `None`.
pub(crate) fn damerau_levenshtein(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    if a == b {
        return Some(0);
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let n = ac.len();
    let m = bc.len();
    if n.abs_diff(m) > max_dist {
        return None;
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }

    let width = m + 1;
    let mut prev2 = vec![0usize; width];
    let mut prev = (0..=m).collect::<Vec<_>>();
    let mut cur = vec![0usize; width];

    for i in 1..=n {
        cur[0] = i;
        let mut row_min = cur[0];
        for j in 1..=m {
            let cost = usize::from(ac[i - 1] != bc[j - 1]);
            let mut best = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && ac[i - 1] == bc[j - 2] && ac[i - 2] == bc[j - 1] {
                best = best.min(prev2[j - 2] + 1);
            }
            cur[j] = best;
            row_min = row_min.min(best);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    (prev[m] <= max_dist).then_some(prev[m])
}

/// Pure digits, empty strings, and 1-char tokens add noise in multi-term relaxed matching.
pub(crate) fn is_noise_token(tok: &str) -> bool {
    let trimmed = tok.trim();
    if trimmed.is_empty() || trimmed.chars().count() < 2 {
        return true;
    }
    trimmed.chars().all(|c| c.is_ascii_digit())
}

/// Split long text into focused clauses/sentences so semantic matching does not dilute local hits.
pub(crate) fn split_chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        for semi in line.split("; ") {
            for dash in semi.split(" — ") {
                for sentence in dash.split(". ") {
                    let s = sentence.trim().trim_matches('.');
                    if s.chars().filter(|c| c.is_alphanumeric()).count() >= 3 {
                        out.push(s);
                        if out.len() >= 16 {
                            return out;
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_inflected_english_and_cyrillic() {
        assert_eq!(stem_prefix("reconciling").as_deref(), Some("reconcil"));
        assert_eq!(stem_prefix("tokens").as_deref(), Some("token"));
        assert_eq!(stem_prefix("календаря").as_deref(), Some("календ"));
        assert_eq!(stem_prefix("abc"), None);
    }

    #[test]
    fn damerau_levenshtein_handles_transpositions_and_cutoff() {
        assert_eq!(damerau_levenshtein("calendar", "calendar", 1), Some(0));
        assert_eq!(damerau_levenshtein("caelndar", "calendar", 1), Some(1));
        assert_eq!(damerau_levenshtein("calender", "calendar", 1), Some(1));
        assert_eq!(damerau_levenshtein("календрь", "календарь", 1), Some(1));
        assert_eq!(damerau_levenshtein("abcdef", "uvwxyz", 2), None);
    }

    #[test]
    fn noise_tokens_and_chunks() {
        assert!(is_noise_token(""));
        assert!(is_noise_token("a"));
        assert!(is_noise_token("0"));
        assert!(is_noise_token("123"));
        assert!(!is_noise_token("go"));
        assert!(!is_noise_token("api"));
        let chunks = split_chunks("First fact about auth. Second fact about rollback; Third note\nFourth line");
        assert_eq!(chunks.len(), 4);
    }
}
