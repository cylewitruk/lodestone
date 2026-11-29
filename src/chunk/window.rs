//! Splits prose into windows of at most a byte budget, aligned to its structure: paragraphs
//! merge up to the budget; a paragraph over it splits at line boundaries, the next window
//! repeating the last line when that is short; a line over it splits at a sentence end, else at
//! whitespace, else at a character boundary. Nothing is dropped.

/// Smallest budget [`windows`] works with, so a split always makes progress.
pub const MIN_BUDGET: usize = 64;

/// One window: its 1-based inclusive source lines and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u32,
    pub end: u32,
    pub text: String,
}

/// A paragraph piece: (line number, text) segments that fit the budget joined by newlines.
type Piece<'a> = Vec<(u32, &'a str)>;

fn joined_len(piece: &[(u32, &str)]) -> usize {
    piece.iter().map(|(_, t)| t.len()).sum::<usize>() + piece.len().saturating_sub(1)
}

/// Windows of `lines`, (line number, text) pairs in which a blank text separates paragraphs,
/// each window's text at most `budget` bytes (at least [`MIN_BUDGET`]).
pub fn windows(lines: &[(u32, &str)], budget: usize) -> Vec<Window> {
    let budget = budget.max(MIN_BUDGET);
    let mut pieces: Vec<Piece> = Vec::new();
    for para in lines.split(|(_, t)| t.trim().is_empty()) {
        if !para.is_empty() {
            split_paragraph(para, budget, &mut pieces);
        }
    }
    let mut out = Vec::new();
    let mut cur: Option<Window> = None;
    for piece in pieces {
        let text = piece.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("\n");
        let (start, end) = (piece[0].0, piece[piece.len() - 1].0);
        match &mut cur {
            Some(w) if w.text.len() + 2 + text.len() <= budget => {
                w.text.push_str("\n\n");
                w.text.push_str(&text);
                w.end = end;
            }
            _ => out.extend(cur.replace(Window { start, end, text })),
        }
    }
    out.extend(cur);
    out
}

/// Pieces of one paragraph, each at most `budget` bytes joined.
fn split_paragraph<'a>(para: &[(u32, &'a str)], budget: usize, out: &mut Vec<Piece<'a>>) {
    let segments = para
        .iter()
        .flat_map(|&(n, t)| split_line(t, budget).into_iter().map(move |s| (n, s)));
    let mut cur: Piece = Vec::new();
    for seg in segments {
        if !cur.is_empty() && joined_len(&cur) + 1 + seg.1.len() > budget {
            let last = cur[cur.len() - 1];
            out.push(std::mem::take(&mut cur));
            if last.1.len() <= budget / 4 && last.1.len() + 1 + seg.1.len() <= budget {
                cur.push(last);
            }
        }
        cur.push(seg);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
}

/// `line` in segments of at most `budget` bytes.
fn split_line(line: &str, budget: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while rest.len() > budget {
        let mut limit = budget;
        while !rest.is_char_boundary(limit) {
            limit -= 1;
        }
        let head = &rest[..limit];
        let sentence = head
            .match_indices(['.', '?', '!'])
            .map(|(i, _)| i + 1)
            .rfind(|&i| rest[i..].starts_with(char::is_whitespace))
            .filter(|&i| i > budget / 2);
        let cut = sentence
            .or_else(|| head.rfind(char::is_whitespace).filter(|&i| i > 0))
            .unwrap_or(limit);
        out.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(text: &str) -> Vec<(u32, &str)> {
        text.lines()
            .enumerate()
            .map(|(i, l)| (i as u32 + 1, l))
            .collect()
    }

    #[test]
    fn paragraphs_merge_up_to_the_budget() {
        let text = format!(
            "{}\n\n{}\n\n{}",
            "a".repeat(30),
            "b".repeat(30),
            "c".repeat(30)
        );
        let w = windows(&numbered(&text), 64);
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].start, w[0].end), (1, 3));
        assert_eq!(
            w[0].text,
            format!("{}\n\n{}", "a".repeat(30), "b".repeat(30))
        );
        assert_eq!((w[1].start, w[1].end), (5, 5));
    }

    #[test]
    fn long_paragraphs_split_at_lines_repeating_a_short_last_line() {
        let lines: Vec<String> = (0..6).map(|i| format!("{i}{}", "x".repeat(14))).collect();
        let text = lines.join("\n");
        let w = windows(&numbered(&text), 64);
        assert!(w.iter().all(|w| w.text.len() <= 64), "{w:?}");
        assert_eq!((w[0].start, w[0].end), (1, 4));
        assert_eq!((w[1].start, w[1].end), (4, 6), "line 4 repeats");
    }

    #[test]
    fn long_lines_split_at_sentences_then_whitespace_without_loss() {
        let line = format!(
            "{}. {}",
            "word ".repeat(10).trim(),
            "more ".repeat(20).trim()
        );
        let w = windows(&[(7, line.as_str())], 64);
        assert!(
            w.iter().all(|w| w.text.len() <= 64 && w.start == 7),
            "{w:?}"
        );
        assert!(w[0].text.ends_with('.'), "{w:?}");
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let rejoined: Vec<String> = w.iter().flat_map(|w| words(&w.text)).collect();
        assert_eq!(rejoined, words(&line));
        let unbroken = "é".repeat(100);
        let w = windows(&[(1, unbroken.as_str())], 64);
        assert_eq!(
            w.iter().map(|w| w.text.as_str()).collect::<String>(),
            unbroken
        );
    }
}
