//! A language's optional docs query (`docs.scm`). `@doc` captures file- or module-level doc
//! comment nodes; consecutive ones merge into one block, split at blank lines. `@prose`
//! captures definitions whose own text is prose (none shipped; e.g. Markdown sections from an
//! overlay), windowed whole. Per pattern, `(#strip! @doc "regex")` removes comment markers from
//! each line, and `(#select-adjacent! @doc @anchor)` keeps only the doc nodes that reach
//! `@anchor` without a blank line, as in tree-sitter-tags.

use std::ops::Range;

use regex::Regex;
use tree_sitter::{
    Language as Grammar, Node, Query, QueryCursor, QueryPredicateArg, StreamingIterator, Tree,
};

pub struct DocsQuery {
    query: Query,
    doc: Option<u32>,
    prose: Option<u32>,
    /// Per pattern: its strip regex and select-adjacent anchor capture.
    rules: Vec<(Option<Regex>, Option<u32>)>,
}

/// One doc block: its byte range and its lines, markers stripped, with 1-based line numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocBlock {
    pub range: Range<usize>,
    pub lines: Vec<(u32, String)>,
}

#[derive(Debug, Default)]
pub struct Docs {
    pub blocks: Vec<DocBlock>,
    /// Byte ranges of prose definitions.
    pub prose: Vec<Range<usize>>,
}

impl DocsQuery {
    pub fn new(grammar: &Grammar, text: &str) -> anyhow::Result<Self> {
        let query = Query::new(grammar, text)?;
        let mut rules = Vec::with_capacity(query.pattern_count());
        for i in 0..query.pattern_count() {
            let (mut strip, mut anchor) = (None, None);
            for p in query.general_predicates(i) {
                match (p.operator.as_ref(), p.args.as_ref()) {
                    ("strip!", [QueryPredicateArg::Capture(_), QueryPredicateArg::String(re)]) => {
                        strip = Some(Regex::new(re)?);
                    }
                    (
                        "select-adjacent!",
                        [QueryPredicateArg::Capture(_), QueryPredicateArg::Capture(a)],
                    ) => anchor = Some(*a),
                    (op, _) => anyhow::bail!("unsupported predicate #{op} in pattern {i}"),
                }
            }
            rules.push((strip, anchor));
        }
        Ok(Self {
            doc: query.capture_index_for_name("doc"),
            prose: query.capture_index_for_name("prose"),
            query,
            rules,
        })
    }

    pub fn extract(&self, tree: &Tree, source: &[u8]) -> Docs {
        let mut nodes: Vec<(Node, Option<&Regex>)> = Vec::new();
        let mut prose = Vec::new();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), source);
        while let Some(m) = matches.next() {
            let (strip, anchor) = &self.rules[m.pattern_index];
            let mut docs: Vec<Node> = Vec::new();
            for c in m.captures() {
                if Some(c.index) == self.doc {
                    docs.push(c.node);
                } else if Some(c.index) == self.prose {
                    prose.push(c.node.byte_range());
                }
            }
            if let Some(a) = anchor {
                let Some(anchor) = m.captures().iter().find(|c| c.index == *a) else {
                    continue;
                };
                let mut next_row = anchor.node.start_position().row;
                let keep = docs
                    .iter()
                    .rev()
                    .take_while(|n| {
                        let adjacent = n.end_position().row + 1 >= next_row;
                        next_row = n.start_position().row;
                        adjacent
                    })
                    .count();
                docs.drain(..docs.len() - keep);
            }
            nodes.extend(docs.into_iter().map(|n| (n, strip.as_ref())));
        }
        nodes.sort_by_key(|(n, _)| n.start_byte());
        nodes.dedup_by_key(|(n, _)| n.byte_range());
        let mut blocks: Vec<DocBlock> = Vec::new();
        let mut last_row = 0;
        for (n, strip) in nodes {
            let lines = node_lines(n, source, strip);
            match blocks.last_mut() {
                Some(b) if n.start_position().row <= last_row + 1 => {
                    b.range.end = n.end_byte();
                    b.lines.extend(lines);
                }
                _ => blocks.push(DocBlock {
                    range: n.byte_range(),
                    lines,
                }),
            }
            last_row = n.end_position().row;
        }
        blocks.retain(|b| b.lines.iter().any(|(_, l)| !l.trim().is_empty()));
        Docs { blocks, prose }
    }
}

/// The lines of `node`'s text, each with `strip` removed, numbered from the node's start row.
fn node_lines(node: Node, source: &[u8], strip: Option<&Regex>) -> Vec<(u32, String)> {
    let text = String::from_utf8_lossy(&source[node.byte_range()]);
    let first = node.start_position().row as u32 + 1;
    text.lines()
        .enumerate()
        .map(|(i, l)| {
            let l = strip.map_or(l.into(), |re| re.replace_all(l, ""));
            (first + i as u32, l.trim_end().to_string())
        })
        .collect()
}

/// Lines the slack around a definition's doc may span: attributes, decorators, a signature.
const SLACK: usize = 32;

/// Each line of `doc` (a definition's doc, markers stripped) with its 1-based line in
/// `source_lines`, found in order from shortly before `def_line`, where the definition starts.
/// A line not found takes the line after the previous one.
pub fn locate<'a>(doc: &'a str, source_lines: &[&str], def_line: u32) -> Vec<(u32, &'a str)> {
    let count = doc.lines().count();
    let def = def_line.saturating_sub(1) as usize;
    let mut cursor = def.saturating_sub(count + SLACK);
    let limit = source_lines.len().min(def + count + SLACK);
    let mut prev = cursor as u32;
    doc.lines()
        .map(|l| {
            let wanted = l.trim();
            let found = (!wanted.is_empty())
                .then(|| (cursor..limit).find(|&i| source_lines[i].contains(wanted)))
                .flatten();
            let line = match found {
                Some(i) => {
                    cursor = i + 1;
                    i as u32 + 1
                }
                None => prev + 1,
            };
            prev = line;
            (line, l)
        })
        .collect()
}

/// `doc` without what comes before its last blank source line: tags queries take every comment
/// above a definition, a license header separated from the doc by a blank line included.
pub fn attached(doc: &str, source_lines: &[&str], def_line: u32) -> String {
    let lines = locate(doc, source_lines, def_line);
    let gap = lines.windows(2).rposition(|w| {
        let (a, b) = (w[0].0 as usize, w[1].0 as usize);
        b > a + 1 && source_lines[a..b - 1].iter().all(|l| l.trim().is_empty())
    });
    match gap {
        Some(i) => lines[i + 1..]
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
        None => doc.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_finds_doc_lines_in_order_before_the_definition() {
        let src = "use x;\n\n/// First line.\n///\n/// Second paragraph.\n#[inline]\nfn f() {}\n";
        let lines: Vec<&str> = src.lines().collect();
        let got = locate("First line.\n\nSecond paragraph.", &lines, 7);
        assert_eq!(
            got,
            vec![(3, "First line."), (4, ""), (5, "Second paragraph.")]
        );
    }

    #[test]
    fn locate_finds_docstrings_after_the_definition_line() {
        let src = "def f():\n    \"\"\"Does f.\n\n    More.\n    \"\"\"\n";
        let lines: Vec<&str> = src.lines().collect();
        let got = locate("Does f.\n\nMore.", &lines, 1);
        assert_eq!(
            got.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
    }

    #[test]
    fn attached_drops_comments_before_a_blank_line() {
        let src = "// Copyright someone.\n// License text.\n\n/// The doc.\n/// More.\n#[derive(Debug)]\nstruct A;\n";
        let lines: Vec<&str> = src.lines().collect();
        let doc = "Copyright someone.\nLicense text.\nThe doc.\nMore.";
        assert_eq!(attached(doc, &lines, 7), "The doc.\nMore.");
        assert_eq!(attached("The doc.\nMore.", &lines, 7), "The doc.\nMore.");
    }
}
