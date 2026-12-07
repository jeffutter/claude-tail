//! Making arbitrary log text safe and the right size for terminal cells.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Removes ANSI escapes and control characters and expands tabs. Written to the
/// terminal as-is, they take no width (or move the cursor) and corrupt the frame.
pub fn clean(text: &str) -> String {
    anstream::adapter::strip_str(text)
        .to_string()
        .replace('\t', "    ")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

/// Cleans and word-wraps. Always returns at least one line.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let options =
        textwrap::Options::new(width.max(1)).wrap_algorithm(textwrap::WrapAlgorithm::FirstFit);
    let mut lines: Vec<String> = clean(text)
        .lines()
        .flat_map(|line| textwrap::wrap(line, &options))
        .map(|line| line.into_owned())
        .collect();
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Cuts to at most `max_bytes` on a character boundary, marking the cut with `...`.
pub fn excerpt(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        text.to_string()
    } else {
        format!("{}...", &text[..text.floor_char_boundary(max_bytes)])
    }
}

/// Shortens to `max_width` columns, replacing the end with `…`.
pub fn truncate_end(line: &str, max_width: usize) -> String {
    truncate(line.chars(), line, max_width, |kept| {
        format!("{}…", kept.iter().collect::<String>())
    })
}

/// Shortens to `max_width` columns, replacing the start with `…`. For paths,
/// where the end is what identifies them.
pub fn truncate_start(line: &str, max_width: usize) -> String {
    truncate(line.chars().rev(), line, max_width, |kept| {
        format!("…{}", kept.iter().rev().collect::<String>())
    })
}

fn truncate(
    chars: impl Iterator<Item = char>,
    line: &str,
    max_width: usize,
    join: impl FnOnce(Vec<char>) -> String,
) -> String {
    if line.width() <= max_width {
        return line.to_string();
    }
    if max_width == 0 {
        return String::new();
    }

    // Reserve one column for the ellipsis.
    let mut budget = max_width - 1;
    let mut kept = Vec::new();
    for c in chars {
        let Some(rest) = budget.checked_sub(c.width().unwrap_or(0)) else {
            break;
        };
        budget = rest;
        kept.push(c);
    }
    join(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_escapes_and_expands_tabs() {
        assert_eq!(clean("1\t\x1b[31mred\x1b[0m\r\n"), "1    red\n");
    }

    #[test]
    fn wrap_breaks_words_longer_than_the_width() {
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
    }

    #[test]
    fn truncation_respects_multibyte_characters() {
        assert_eq!(truncate_end("héllo wörld", 6), "héllo…");
        assert_eq!(truncate_start("héllo wörld", 6), "…wörld");
        assert_eq!(excerpt("aé", 2), "a...");
    }
}
