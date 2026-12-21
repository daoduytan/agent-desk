use std::ops::Range;

/// Folds Vietnamese diacritics (NFC precomposed and macOS NFD combining marks)
/// and `đ`/`Đ` into ASCII search tokens in lowercase, trimmed.
pub fn normalize_search_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        for lc in ch.to_lowercase() {
            if ('\u{0300}'..='\u{036F}').contains(&lc) {
                continue;
            }
            out.push(fold_vietnamese_char(lc));
        }
    }
    out.trim().to_string()
}

/// Scores a Spotlight match across `primary` and `secondaries`, requiring every
/// whitespace-delimited query token to match at least one field.
pub fn score_spotlight_match(query: &str, primary: &str, secondaries: &[&str]) -> Option<u32> {
    let norm_query = normalize_search_text(query);
    let tokens: Vec<&str> = norm_query.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let norm_primary = normalize_search_text(primary);
    let norm_secondaries: Vec<String> = secondaries
        .iter()
        .map(|s| normalize_search_text(s))
        .filter(|s| !s.is_empty())
        .collect();

    let joined = tokens.join(" ");
    let full_bonus: u32 = if !norm_primary.is_empty() {
        if norm_primary == joined {
            400
        } else if norm_primary.starts_with(&joined) {
            200
        } else if norm_primary.contains(&joined) {
            80
        } else {
            0
        }
    } else {
        0
    };

    let mut total: u64 = 0;
    for &token in &tokens {
        let primary_score = score_token_in_text(token, &norm_primary, true);
        let mut best_secondary = 0u32;
        for sec in &norm_secondaries {
            let score = score_token_in_text(token, sec, false);
            if score > best_secondary {
                best_secondary = score;
            }
        }
        let weighted_secondary = best_secondary / 4;
        let best = primary_score.max(weighted_secondary);
        if best == 0 {
            return None;
        }
        total = total.saturating_add(u64::from(best));
    }

    let avg = (total as f64 / tokens.len() as f64).round() as u32;
    Some(avg.saturating_add(full_bonus))
}

/// Computes merged UTF-8 byte ranges in `original` matching Vietnamese-folded
/// tokens of `query` (substring first, then ordered subsequence fallback).
pub fn compute_highlight_ranges(original: &str, query: &str) -> Vec<Range<usize>> {
    let norm_query = normalize_search_text(query);
    let tokens: Vec<&str> = norm_query.split_whitespace().collect();
    if original.is_empty() || tokens.is_empty() {
        return Vec::new();
    }

    // Build folded ASCII/lowercase string alongside the original UTF-8 byte span
    // for every folded character (absorbing trailing NFD combining marks).
    let mut folded = String::with_capacity(original.len());
    let mut byte_spans: Vec<(usize, Range<usize>)> = Vec::with_capacity(original.len());
    let mut iter = original.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let mut end = start.saturating_add(ch.len_utf8());
        while let Some(&(_, next_ch)) = iter.peek() {
            if ('\u{0300}'..='\u{036F}').contains(&next_ch) {
                end = end.saturating_add(next_ch.len_utf8());
                iter.next();
            } else {
                break;
            }
        }
        for lc in ch.to_lowercase() {
            if ('\u{0300}'..='\u{036F}').contains(&lc) {
                continue;
            }
            let folded_ch = fold_vietnamese_char(lc);
            let folded_pos = folded.len();
            folded.push(folded_ch);
            byte_spans.push((folded_pos, start..end));
        }
    }

    if folded.is_empty() {
        return Vec::new();
    }

    let mut raw_ranges: Vec<Range<usize>> = Vec::new();
    for token in tokens {
        if let Some(match_start) = folded.find(token) {
            let match_end = match_start.saturating_add(token.len());
            let mut orig_start: Option<usize> = None;
            let mut orig_end: usize = 0;
            for (fpos, span) in &byte_spans {
                if *fpos >= match_start && *fpos < match_end {
                    if orig_start.is_none() {
                        orig_start = Some(span.start);
                    }
                    orig_end = orig_end.max(span.end);
                }
            }
            if let Some(s) = orig_start
                && orig_end > s
            {
                raw_ranges.push(s..orig_end);
            }
            continue;
        }

        // Ordered subsequence fallback for fuzzy matches
        let mut cursor = 0usize;
        let mut matched_spans: Vec<Range<usize>> = Vec::new();
        let mut ok = true;
        for target_ch in token.chars() {
            if let Some(rel_idx) = folded[cursor..].find(target_ch) {
                let abs_pos = cursor.saturating_add(rel_idx);
                if let Some((_, span)) = byte_spans.iter().find(|(fp, _)| *fp == abs_pos) {
                    matched_spans.push(span.clone());
                }
                cursor = abs_pos.saturating_add(target_ch.len_utf8());
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            raw_ranges.extend(matched_spans);
        }
    }

    if raw_ranges.len() <= 1 {
        return raw_ranges;
    }
    raw_ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(raw_ranges.len());
    for range in raw_ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn fold_vietnamese_char(ch: char) -> char {
    match ch {
        'đ' | 'Đ' => 'd',
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ'
        | 'ẫ' | 'ậ' => 'a',
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở'
        | 'ỡ' | 'ợ' => 'o',
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
        other => other,
    }
}

fn is_word_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '-' | '_' | '/' | '.' | ':' | '(' | ')' | '[' | ']' | '{' | '}'
        )
}

fn score_token_in_text(token: &str, normalized_text: &str, allow_fuzzy: bool) -> u32 {
    if normalized_text.is_empty() || token.is_empty() {
        return 0;
    }
    if normalized_text == token {
        return 1000;
    }
    if normalized_text.starts_with(token) {
        return 820;
    }

    let mut search_from = 0usize;
    let mut has_substring = false;
    while let Some(rel_idx) = normalized_text[search_from..].find(token) {
        has_substring = true;
        let abs_idx = search_from.saturating_add(rel_idx);
        if abs_idx > 0
            && let Some(prev_ch) = normalized_text[..abs_idx].chars().next_back()
            && is_word_boundary(prev_ch)
        {
            return 700;
        }
        let Some(first_ch) = normalized_text[abs_idx..].chars().next() else {
            break;
        };
        search_from = abs_idx.saturating_add(first_ch.len_utf8());
    }
    if has_substring {
        return 560;
    }

    if !allow_fuzzy {
        return 0;
    }

    let mut text_chars = normalized_text.chars().enumerate();
    let mut token_len = 0usize;
    let mut consecutive = 0usize;
    let mut prev_match_idx: Option<usize> = None;

    for target_ch in token.chars() {
        token_len = token_len.saturating_add(1);
        let Some((found_idx, _)) = text_chars.find(|&(_, ch)| ch == target_ch) else {
            return 0;
        };
        if let Some(prev) = prev_match_idx
            && found_idx == prev.saturating_add(1)
        {
            consecutive = consecutive.saturating_add(1);
        }
        prev_match_idx = Some(found_idx);
    }

    let compactness = if token_len > 1 {
        consecutive as f64 / (token_len - 1) as f64
    } else {
        0.0
    };
    let bonus = (compactness * 80.0).round() as u32;
    320u32.saturating_add(bonus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_search_text_folds_vietnamese_nfc_mac_nfd_and_d_stroke() {
        assert_eq!(normalize_search_text("Định dạng Dự án"), "dinh dang du an");
        assert_eq!(
            normalize_search_text("Du\u{031b} a\u{0301}n Tiếng Vie\u{0323}\u{0302}t"),
            "du an tieng viet"
        );
        assert_eq!(normalize_search_text("đồ án ĐẶC BIỆT"), "do an dac biet");
        assert_eq!(
            normalize_search_text("  ÀÁẢÃẠ ĂẰẮẲẴẶ ÂẦẤẨẪẬ ÈÉẺẼẸ ÊỀẾỂỄỆ ÌÍỈĨỊ  "),
            "aaaaa aaaaaa aaaaaa eeeee eeeeee iiiii"
        );
        assert_eq!(
            normalize_search_text("ÒÓỎÕỌ ÔỒỐỔỖỘ ƠỜỚỞỠỢ ÙÚỦŨỤ ƯỪỨỬỮỰ ỲÝỶỸỴ"),
            "ooooo oooooo oooooo uuuuu uuuuuu yyyyy"
        );
        assert_eq!(normalize_search_text("   \u{0301}  "), "");
    }

    #[test]
    fn score_spotlight_match_ranks_tiers_requires_and_tokens_and_avoids_secondary_fuzzy() {
        assert_eq!(score_spotlight_match("", "alpha", &[]), None);
        assert_eq!(score_spotlight_match("   ", "alpha", &[]), None);

        let exact = score_spotlight_match("alpha", "alpha", &[]).expect("exact match");
        let prefix = score_spotlight_match("alp", "alpha", &[]).expect("prefix match");
        let word_boundary =
            score_spotlight_match("beta", "alpha beta", &[]).expect("word boundary match");
        let substring = score_spotlight_match("lph", "alpha", &[]).expect("substring match");
        let fuzzy = score_spotlight_match("aph", "alpha", &[]).expect("fuzzy match");

        assert_eq!(exact, 1400);
        assert_eq!(prefix, 1020);
        assert_eq!(word_boundary, 780);
        assert_eq!(substring, 640);
        assert!((320..=400).contains(&fuzzy), "fuzzy={fuzzy}");
        assert!(exact > prefix);
        assert!(prefix > word_boundary);
        assert!(word_boundary > substring);
        assert!(substring > fuzzy);

        // Denser fuzzy subsequence ranks higher than sparser one, and multi-byte UTF-8 is safe
        let dense_fuzzy = score_spotlight_match("abcd", "ab_cd", &[]).expect("dense fuzzy");
        let sparse_fuzzy = score_spotlight_match("abcd", "a_b_c_d", &[]).expect("sparse fuzzy");
        assert!(dense_fuzzy > sparse_fuzzy);
        assert_eq!(sparse_fuzzy, 320);
        assert!((320..=400).contains(&dense_fuzzy));
        assert_eq!(score_spotlight_match("本", "日本", &[]), Some(560 + 80));

        // Word-boundary delimiters on primary
        assert_eq!(score_spotlight_match("bar", "foo_bar", &[]), Some(780));
        assert_eq!(score_spotlight_match("rs", "src/main.rs", &[]), Some(780));

        // Multi-token AND requires all tokens to match primary or secondary
        assert_eq!(score_spotlight_match("du an thieu", "Dự án mới", &[]), None);
        let mixed = score_spotlight_match("du backend", "Dự án mới", &["workspace/backend"])
            .expect("mixed primary + secondary match");
        assert!(mixed > 0);

        // Secondary match uses 1/4 weight and forbids fuzzy subsequence matching
        assert_eq!(score_spotlight_match("ab", "xyz", &["a_b"]), None);
        let sec_exact = score_spotlight_match("backend", "xyz", &["backend"]).expect("sec exact");
        let sec_prefix = score_spotlight_match("back", "xyz", &["backend"]).expect("sec prefix");
        let sec_word = score_spotlight_match("end", "xyz", &["back_end"]).expect("sec word");
        let sec_sub = score_spotlight_match("cke", "xyz", &["backend"]).expect("sec sub");
        assert_eq!(sec_exact, 250);
        assert_eq!(sec_prefix, 205);
        assert_eq!(sec_word, 175);
        assert_eq!(sec_sub, 140);

        // Full-query bonus tiers on primary field
        let full_exact = score_spotlight_match("du an", "du an", &[]).expect("full exact");
        let full_prefix = score_spotlight_match("du an", "du an moi", &[]).expect("full prefix");
        let full_sub =
            score_spotlight_match("du an", "quan ly du an", &[]).expect("full substring");
        let reordered = score_spotlight_match("an du", "du an", &[]).expect("reordered");
        assert!(full_exact > full_prefix);
        assert!(full_prefix > full_sub);
        assert!(full_sub > reordered);

        // Vietnamese NFD target matches ASCII query
        assert!(
            score_spotlight_match(
                "du an tieng viet",
                "Du\u{031b} a\u{0301}n Tiếng Vie\u{0323}\u{0302}t",
                &[]
            )
            .is_some()
        );
    }

    #[test]
    fn compute_highlight_ranges_handles_vietnamese_diacritics_multi_token_and_fuzzy() {
        assert_eq!(compute_highlight_ranges("Alpha", ""), Vec::new());
        assert_eq!(compute_highlight_ranges("", "abc"), Vec::new());

        // Exact & substring match
        let ranges = compute_highlight_ranges("Fix auth bug", "auth");
        assert_eq!(ranges, vec![4..8]);
        assert_eq!(&"Fix auth bug"[ranges[0].clone()], "auth");

        // Vietnamese NFC & đ/Đ folding preserves exact UTF-8 byte spans
        let vn = "Định dạng Dự án";
        let vn_ranges = compute_highlight_ranges(vn, "dinh du");
        let highlighted: Vec<&str> = vn_ranges.iter().map(|r| &vn[r.clone()]).collect();
        assert_eq!(highlighted, vec!["Định", "Dự"]);

        // NFD combining marks are absorbed into the character's byte span
        let nfd = "Du\u{031b} a\u{0301}n";
        let nfd_ranges = compute_highlight_ranges(nfd, "du");
        assert_eq!(nfd_ranges.len(), 1);
        assert_eq!(&nfd[nfd_ranges[0].clone()], "Du\u{031b}");

        // Ordered subsequence fallback for fuzzy token
        let fuzzy = compute_highlight_ranges("alpha", "aph");
        let fuzzy_parts: Vec<&str> = fuzzy.iter().map(|r| &("alpha")[r.clone()]).collect();
        assert_eq!(fuzzy_parts, vec!["a", "ph"]);

        // Non-matching token produces empty ranges
        assert_eq!(compute_highlight_ranges("alpha", "zzz"), Vec::new());
    }
}
