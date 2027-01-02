//! How well a title matches the words typed.
use super::*;

/// Flatten all delivered source pages in declared source order. Stable
/// deduplication means an item keeps the metadata from its highest-priority
/// source even when that source responds later.
pub(super) fn unique_search_results(targets: &[SearchTarget]) -> Vec<MetaPreview> {
    let mut seen = HashSet::new();
    targets
        .iter()
        .flat_map(|target| target.results.iter())
        .filter(|meta| !meta.id.is_empty() && seen.insert(unified_search::result_key(meta)))
        .cloned()
        .collect()
}

#[cfg(test)]
pub(super) fn ranked_search_results(query: &str, targets: &[SearchTarget]) -> Vec<MetaPreview> {
    let mut results = unique_search_results(targets);
    // Stable sorting preserves declared source and provider result order for
    // equally relevant rows.
    results.sort_by_cached_key(|meta| std::cmp::Reverse(search_relevance_score(query, meta)));
    results
}

#[cfg(test)]
pub(super) fn search_relevance_score(query: &str, meta: &MetaPreview) -> u32 {
    #[cfg(test)]
    search_publication_bench::score_call();
    let title = meta.title();
    let year = meta.year_str();
    search_match_score(query, &title, year.as_deref())
}

/// Rank exact, prefix, phrase, complete-token and typo-tolerant title matches
/// in descending tiers. Weak partial-token matches remain at the bottom, and
/// all provider results stay visible regardless of score.
#[cfg(test)]
pub(super) fn search_match_score(query: &str, title: &str, year: Option<&str>) -> u32 {
    let query = normalize_search_text(query);
    let title = normalize_search_text(title);
    let year = year.map(normalize_search_text);
    search_match_score_normalized(&query, &title, year.as_deref())
}

pub(super) fn search_match_score_normalized(query: &str, title: &str, year: Option<&str>) -> u32 {
    if query.is_empty() || title.is_empty() {
        return 0;
    }

    let mut title_and_year = title.to_owned();
    if let Some(year) = year
        && !year.is_empty()
    {
        title_and_year.push(' ');
        title_and_year.push_str(year);
    }

    if query == title {
        return 1_000_000;
    }
    if query == title_and_year {
        return 990_000;
    }

    let suffix_len = title_and_year
        .chars()
        .count()
        .saturating_sub(query.chars().count());
    if title.starts_with(query) || title_and_year.starts_with(query) {
        return 900_000u32.saturating_sub(suffix_len.min(10_000) as u32);
    }

    let padded_title = format!(" {title_and_year} ");
    let padded_query = format!(" {query} ");
    if let Some(position) = padded_title.find(&padded_query) {
        return 820_000u32.saturating_sub(position.min(10_000) as u32 * 10);
    }

    let query_tokens: Vec<&str> = query.split_whitespace().collect();
    let title_tokens: Vec<&str> = title_and_year.split_whitespace().collect();
    if query_tokens.is_empty() || title_tokens.is_empty() {
        return 0;
    }

    // Match exact tokens first and then the strongest remaining fuzzy pairs.
    // This is a one-to-one assignment, so one generic title word cannot stand
    // in for several query words. Short words stay exact-only to avoid noisy
    // fuzzy hits such as matching unrelated three-letter titles.
    let mut candidates = Vec::new();
    for (query_index, query_token) in query_tokens.iter().enumerate() {
        for (title_index, title_token) in title_tokens.iter().enumerate() {
            let similarity = if query_token == title_token {
                1_000
            } else if query_token.chars().all(char::is_numeric)
                || query_token.chars().count() < 4
                || title_token.chars().count() < 4
            {
                0
            } else {
                normalized_edit_similarity(query_token, title_token)
            };
            if similarity == 1_000 || similarity >= 700 {
                candidates.push((similarity, query_index, title_index));
            }
        }
    }
    candidates.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });

    let mut used_query = vec![false; query_tokens.len()];
    let mut used_title = vec![false; title_tokens.len()];
    let mut matches = Vec::new();
    for (similarity, query_index, title_index) in candidates {
        if !used_query[query_index] && !used_title[title_index] {
            used_query[query_index] = true;
            used_title[title_index] = true;
            matches.push((query_index, title_index, similarity));
        }
    }

    let exact_hits = matches
        .iter()
        .filter(|(_, _, score)| *score == 1_000)
        .count();
    let fuzzy_hits = matches.len() - exact_hits;
    if matches.len() == query_tokens.len() {
        if fuzzy_hits == 0 {
            return 720_000;
        }
        let average_fuzzy = matches
            .iter()
            .filter(|(_, _, score)| *score < 1_000)
            .map(|(_, _, score)| *score)
            .sum::<u32>()
            / fuzzy_hits as u32;
        return 600_000 + exact_hits.min(20) as u32 * 1_000 + average_fuzzy / 20;
    }

    // Partial matching needs at least two useful tokens and roughly two
    // thirds of the query. This keeps a shared word from ranking above a
    // complete typo-tolerant title match.
    if matches.len() > 1 && matches.len() * 3 >= query_tokens.len() * 2 {
        return 300_000
            + (matches.len() as u32 * 100_000 / query_tokens.len() as u32)
            + exact_hits.min(20) as u32 * 1_000;
    }

    // Compare the whole query with short title-word windows for joined or
    // split names (for example "spiderman" / "spider man"). Keep numeric
    // tokens exact even in this fallback.
    let numeric_tokens_match = query_tokens
        .iter()
        .filter(|token| token.chars().all(char::is_numeric))
        .all(|query_token| title_tokens.contains(query_token));
    if query.chars().count() < 3 || !numeric_tokens_match {
        return 0;
    }
    let min_window = query_tokens.len().saturating_sub(1).max(1);
    let max_window = (query_tokens.len() + 1).min(title_tokens.len());
    if min_window > max_window {
        return 0;
    }
    let mut best_similarity = 0;
    for width in min_window..=max_window {
        for start in 0..=title_tokens.len() - width {
            let window = title_tokens[start..start + width].join(" ");
            best_similarity = best_similarity.max(normalized_edit_similarity(query, &window));
        }
    }
    if best_similarity >= 750 {
        550_000 + best_similarity * 100
    } else {
        0
    }
}

pub(super) fn normalize_search_text(value: &str) -> String {
    let mut normalized = String::new();
    let mut pending_space = false;
    for character in value
        .nfd()
        .flat_map(char::to_lowercase)
        .filter(|character| !is_combining_mark(*character))
    {
        if character.is_alphanumeric() {
            if pending_space && !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push(character);
            pending_space = false;
        } else {
            pending_space = true;
        }
    }
    normalized
}

/// Similarity on a 0..=1000 scale, using Damerau-Levenshtein distance so an
/// adjacent transposition counts as one typo.
pub(super) fn normalized_edit_similarity(left: &str, right: &str) -> u32 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let max_len = left.len().max(right.len());
    if max_len == 0 {
        return 1_000;
    }
    let distance = damerau_levenshtein(&left, &right).min(max_len);
    ((max_len - distance) * 1_000 / max_len) as u32
}

pub(super) fn damerau_levenshtein(left: &[char], right: &[char]) -> usize {
    // OSA distance is symmetric; keep the three row buffers on the shorter side.
    let (left, right) = if left.len() < right.len() {
        (right, left)
    } else {
        (left, right)
    };
    let mut older = vec![0; right.len() + 1];
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for left_index in 1..=left.len() {
        current[0] = left_index;
        for right_index in 1..=right.len() {
            let substitution_cost = usize::from(left[left_index - 1] != right[right_index - 1]);
            current[right_index] = (previous[right_index] + 1)
                .min(current[right_index - 1] + 1)
                .min(previous[right_index - 1] + substitution_cost);
            if left_index > 1
                && right_index > 1
                && left[left_index - 1] == right[right_index - 2]
                && left[left_index - 2] == right[right_index - 1]
            {
                current[right_index] = current[right_index].min(older[right_index - 2] + 1);
            }
        }
        std::mem::swap(&mut older, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}
