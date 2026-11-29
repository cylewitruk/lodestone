//! The output format (one line per item). This format is the product; keep it stable:
//! `rel_path:line:col  lines start-end  signature  — first doc line`, signature ≤ 120 chars,
//! doc ≤ 100. `line:col` is the name's position in compiler style (for editors and language
//! servers); `start-end` is the definition's inclusive line range, preceding doc comments
//! excluded. A hit that matched through one of the definition's passages (a window of a long
//! doc or prose section) ends `— passage start-end: first passage line` instead. All numbers
//! are 1-based; columns count characters.

use std::path::Path;

use crate::chunk::Item;

const SIG_MAX: usize = 120;
const DOC_MAX: usize = 100;

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

/// The signature with the bare name replaced by the qualified name, or `kind qualified_name`
/// when the signature does not mention the name.
pub fn display_signature(item: &Item) -> String {
    let sig = &item.signature;
    if let Some(pos) = find_word(sig, &item.name) {
        if item.qualified_name != item.name {
            return format!(
                "{}{}{}",
                &sig[..pos],
                item.qualified_name,
                &sig[pos + item.name.len()..]
            );
        }
        return sig.clone();
    }
    format!("{} {}", item.kind, item.qualified_name)
}

fn find_word(hay: &str, word: &str) -> Option<usize> {
    if word.is_empty() {
        return None;
    }
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(i) = hay[from..].find(word) {
        let start = from + i;
        let end = start + word.len();
        let before_ok = hay[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident(c));
        let after_ok = hay[end..].chars().next().is_none_or(|c| !is_ident(c));
        if before_ok && after_ok {
            return Some(start);
        }
        from = end;
    }
    None
}

/// `path:line:col  lines start-end`; items indexed before name positions existed show the
/// start line without a column.
pub fn location(item: &Item) -> String {
    let at = if item.name_line > 0 {
        format!("{}:{}:{}", item.rel_path, item.name_line, item.name_column)
    } else {
        format!("{}:{}", item.rel_path, item.line_start)
    };
    format!("{at}  lines {}-{}", item.line_start, item.line_end)
}

pub fn line(item: &Item) -> String {
    let location = location(item);
    let sig = clip(&display_signature(item), SIG_MAX);
    if let Some((start, end)) = item.passage() {
        let excerpt = clip(item.excerpt(), DOC_MAX);
        return format!("{location}  {sig}  — passage {start}-{end}: {excerpt}");
    }
    match item.doc_first_line() {
        "" => format!("{location}  {sig}"),
        doc => format!("{location}  {sig}  — {}", clip(doc, DOC_MAX)),
    }
}

/// The first `n` source lines of the item (of its passage, for one), read from the worktree.
pub fn body(root: &Path, item: &Item, n: usize) -> String {
    let Ok(text) = std::fs::read_to_string(root.join(&item.rel_path)) else {
        return String::new();
    };
    let (start, end) = item.passage().unwrap_or((item.line_start, item.line_end));
    text.lines()
        .skip(start.saturating_sub(1) as usize)
        .take(n.min((end + 1).saturating_sub(start) as usize))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, qualified: &str, sig: &str, doc: &str) -> Item {
        Item {
            rel_path: "stacks-common/src/util/retry.rs".into(),
            language: "rust".into(),
            kind: "function".into(),
            name: name.into(),
            qualified_name: qualified.into(),
            line_start: 19,
            line_end: 30,
            name_line: 19,
            name_column: 8,
            signature: sig.into(),
            doc: doc.into(),
            is_test: false,
            tagged: true,
            text: String::new(),
            ..Item::default()
        }
    }

    #[test]
    fn plan_example_lines() {
        let i = item(
            "RetryReader",
            "RetryReader",
            "struct RetryReader<'a, R: Read>",
            "Wrap a Read so that we store a copy of what was read\nmore",
        );
        assert_eq!(
            line(&i),
            "stacks-common/src/util/retry.rs:19:8  lines 19-30  struct RetryReader<'a, R: Read>  — Wrap a Read so that we store a copy of what was read"
        );
        let m = item(
            "since",
            "ClarityVersion::since",
            "pub fn since(v: ClarityVersion)",
            "",
        );
        assert_eq!(
            line(&m),
            "stacks-common/src/util/retry.rs:19:8  lines 19-30  pub fn ClarityVersion::since(v: ClarityVersion)"
        );
        let long = item(
            "f",
            "f",
            &format!("fn f({})", "x".repeat(200)),
            &"d".repeat(150),
        );
        let l = line(&long);
        assert!(l.contains('…'));
        let sig_part = l.split("  ").nth(2).unwrap();
        assert_eq!(sig_part.chars().count(), 120);
        let legacy = Item {
            name_line: 0,
            name_column: 0,
            ..i
        };
        assert!(line(&legacy).starts_with("stacks-common/src/util/retry.rs:19  lines 19-30  "));
    }

    #[test]
    fn passage_lines_show_the_owner_and_the_passage() {
        let p = Item {
            text: "path mod tests\n\nthe protocol mandates at most 256\nmore".into(),
            passage_start: 77,
            passage_end: 80,
            ..item("tests", "tests", "pub mod tests;", "")
        };
        assert_eq!(
            line(&p),
            "stacks-common/src/util/retry.rs:19:8  lines 19-30  pub mod tests;  — passage 77-80: the protocol mandates at most 256"
        );
    }
}
