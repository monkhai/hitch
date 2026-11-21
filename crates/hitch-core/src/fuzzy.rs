//! Fuzzy matching for the palettes: the query's characters must appear in order
//! (case-insensitively); matches score higher at word starts, in runs, and near the start.

/// A match: its score (higher is better) and the char indices of `candidate` it used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    pub positions: Vec<usize>,
}

/// Scores `candidate` against `query`. An empty query matches everything with score 0.
/// Whitespace in the query is ignored, so "split dn" finds "Split Down".
pub fn score(query: &str, candidate: &str) -> Option<Match> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some(Match { score: 0, positions: Vec::new() });
    }
    let chars: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    if q.len() > lower.len() {
        return None;
    }
    // Dynamic programming over (query index, candidate index): best score of matching q[..=i]
    // with q[i] at candidate position j. O(|q|·|c|), fine for palette-sized lists.
    const NONE: i32 = i32::MIN / 2;
    let n = lower.len();
    let mut best = vec![vec![NONE; n]; q.len()];
    let mut from = vec![vec![usize::MAX; n]; q.len()];
    let bonus = |j: usize| -> i32 {
        if j == 0 {
            return 10;
        }
        let prev = chars[j - 1];
        let cur = chars[j];
        if !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase()) { 8 } else { 0 }
    };
    for i in 0..q.len() {
        let mut run_best = NONE; // best[i-1][k] over k < j, tracked incrementally
        let mut run_at = usize::MAX;
        for j in 0..n {
            if i > 0 && j > 0 && best[i - 1][j - 1] > run_best {
                run_best = best[i - 1][j - 1];
                run_at = j - 1;
            }
            if lower[j] != q[i] {
                continue;
            }
            let base = 16 + bonus(j);
            if i == 0 {
                best[0][j] = base - (j as i32).min(15);
            } else {
                // Either continue a run from j-1, or jump from any earlier match.
                let consecutive = if j > 0 && best[i - 1][j - 1] > NONE { best[i - 1][j - 1] + 12 } else { NONE };
                let jump = if run_best > NONE { run_best - 1 } else { NONE };
                if consecutive >= jump && consecutive > NONE {
                    best[i][j] = consecutive + base;
                    from[i][j] = j - 1;
                } else if jump > NONE {
                    best[i][j] = jump + base;
                    from[i][j] = run_at;
                }
            }
        }
    }
    let last = q.len() - 1;
    let (mut j, &score) = best[last].iter().enumerate().max_by_key(|(_, s)| **s)?;
    if score <= NONE {
        return None;
    }
    let mut positions = vec![0; q.len()];
    for i in (0..q.len()).rev() {
        positions[i] = j;
        if i > 0 {
            j = from[i][j];
        }
    }
    // Shorter candidates win ties.
    Some(Match { score: score - (n as i32) / 4, positions })
}

/// Filters and sorts `items` by `score` against their text, best first; stable for ties.
pub fn rank<'a, T>(query: &str, items: &'a [T], text: impl Fn(&T) -> &str) -> Vec<(&'a T, Match)> {
    let mut out: Vec<(usize, &T, Match)> =
        items.iter().enumerate().filter_map(|(i, it)| score(query, text(it)).map(|m| (i, it, m))).collect();
    out.sort_by(|a, b| b.2.score.cmp(&a.2.score).then(a.0.cmp(&b.0)));
    out.into_iter().map(|(_, it, m)| (it, m)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_required() {
        assert!(score("sd", "Split Down").is_some());
        assert!(score("ds", "Split Down").is_none()); // no 's' after the 'd'
        assert!(score("xyz", "Split Down").is_none());
    }

    #[test]
    fn positions_are_increasing_and_match() {
        let m = score("spd", "Split Down").unwrap();
        assert_eq!(m.positions, vec![0, 1, 6]);
    }

    #[test]
    fn word_starts_beat_middles() {
        let a = score("sd", "Split Down").unwrap().score;
        let b = score("sd", "misdirect").unwrap().score;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn ranking() {
        let items = ["Close Tab", "New Tab", "Next Tab", "Split Down"];
        let r: Vec<_> = rank("nt", &items, |s| s).into_iter().map(|(s, _)| *s).collect();
        assert_eq!(&r[..2], &["New Tab", "Next Tab"]);
    }
}
