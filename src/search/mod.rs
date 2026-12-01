//! Hybrid search over one snapshot: filtered kNN (code and doc vectors) + filtered BM25, each
//! list grouped by owner (an item and its passages) → reciprocal rank fusion → one row per
//! owner, its best-ranked item → optional rerank → top-k. Never touches index state.

pub mod format;
pub mod rerank;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::Context;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::chunk::Item;
use crate::config::SearchConfig;
use crate::index::{ItemRow, Lexical, Snapshot};

/// Scope filters, applied inside the vector and lexical searches (invariant 5: they never touch
/// index state).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Filters {
    pub from_unit: Option<String>,
    /// Repo-relative globs (`*` stays within a directory, `**` crosses them). A pattern also
    /// matches everything under a directory it names; one starting with `!` excludes.
    pub paths: Vec<String>,
    pub language: Option<String>,
    pub kinds: Vec<String>,
    pub include_tests: bool,
    /// Match definitions through their code only: doc passages and the doc-vector list are
    /// left out, so every similarity compares against code.
    pub code_only: bool,
}

/// [`Filters`] compiled against one snapshot: which item ids a search may return.
struct Admit {
    items: Arc<HashMap<u64, Arc<ItemRow>>>,
    units: Option<BTreeSet<String>>,
    include: Option<GlobSet>,
    exclude: GlobSet,
    language: Option<String>,
    kinds: Vec<String>,
    include_tests: bool,
    code_only: bool,
}

impl Admit {
    fn new(snap: &Snapshot, f: &Filters, notes: &mut Vec<String>) -> anyhow::Result<Self> {
        let units = match &f.from_unit {
            Some(u) if snap.graph.has_edges() => {
                let set = snap.graph.allowed_from(u);
                if set.is_none() {
                    notes.push(format!("unknown unit {u}; from_unit ignored"));
                }
                set
            }
            Some(_) => {
                notes.push("no build graph provider matched; from_unit ignored".into());
                None
            }
            None => None,
        };
        let (excludes, includes): (Vec<&str>, Vec<&str>) = f
            .paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .partition(|p| p.starts_with('!'));
        let excludes: Vec<&str> = excludes.iter().map(|p| &p[1..]).collect();
        Ok(Self {
            items: snap.items.clone(),
            units,
            include: (!includes.is_empty())
                .then(|| globs(&includes))
                .transpose()?,
            exclude: globs(&excludes)?,
            language: f.language.clone(),
            kinds: f.kinds.clone(),
            include_tests: f.include_tests,
            code_only: f.code_only,
        })
    }

    /// Whether item `id` is in the snapshot and passes every filter.
    fn admits(&self, id: u64) -> bool {
        let Some(row) = self.items.get(&id) else {
            return false;
        };
        let it = &row.item;
        self.units
            .as_ref()
            .is_none_or(|units| row.unit.as_ref().is_some_and(|u| units.contains(u)))
            && self
                .language
                .as_ref()
                .is_none_or(|l| it.language.eq_ignore_ascii_case(l))
            && (self.kinds.is_empty() || self.kinds.contains(&it.kind))
            && (self.include_tests || !it.is_test)
            && !(self.code_only && it.passage().is_some())
            && self
                .include
                .as_ref()
                .is_none_or(|g| g.is_match(&it.rel_path))
            && !self.exclude.is_match(&it.rel_path)
    }
}

/// `patterns` as one set; each also matches everything under the directory it may name.
fn globs(patterns: &[&str]) -> anyhow::Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for p in patterns {
        let p = p.trim_start_matches("./").trim_end_matches('/');
        for g in [p.to_string(), format!("{p}/**")] {
            set.add(
                GlobBuilder::new(&g)
                    .literal_separator(true)
                    .build()
                    .with_context(|| format!("invalid path glob `{p}`"))?,
            );
        }
    }
    Ok(set.build()?)
}

/// What an item belongs to: passages carry their owner's path, first line and name, so an
/// owner and its passages share a key (as do identical definitions indexed twice).
type OwnerKey<'a> = (&'a str, u32, &'a str);

fn owner_key(it: &Item) -> OwnerKey<'_> {
    (&it.rel_path, it.line_start, &it.name)
}

/// `hits` with only each owner's first (best) hit, so ranks count owners.
fn by_owner(hits: Vec<(u64, f32)>, items: &HashMap<u64, Arc<ItemRow>>) -> Vec<(u64, f32)> {
    let mut seen = std::collections::HashSet::new();
    hits.into_iter()
        .filter(|(id, _)| {
            items
                .get(id)
                .is_none_or(|r| seen.insert(owner_key(&r.item)))
        })
        .collect()
}

/// [`by_owner`] of `fetch(n)`, fetching up to four times `k` hits while fewer than `k` owners
/// come back from a list that may hold more.
fn owners(
    k: usize,
    items: &HashMap<u64, Arc<ItemRow>>,
    mut fetch: impl FnMut(usize) -> anyhow::Result<Vec<(u64, f32)>>,
) -> anyhow::Result<Vec<(u64, f32)>> {
    let mut n = k;
    loop {
        let hits = fetch(n)?;
        let full = hits.len() >= n;
        let grouped = by_owner(hits, items);
        if grouped.len() >= k || !full || n >= 4 * k {
            return Ok(grouped);
        }
        n *= 2;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Hit {
    /// The owner's best-ranked item: the owner itself or one of its passages.
    pub row: Arc<ItemRow>,
    /// Fused score (higher is better; not comparable across queries).
    pub score: f32,
    /// Cosine similarity to the query, when the item was a vector candidate.
    pub similarity: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub hits: Vec<Hit>,
    pub stale: bool,
    pub notes: Vec<String>,
}

/// Sentences of a multi-sentence query worth embedding on their own (at least `min_words`
/// words). Returns nothing for single-sentence queries.
pub fn sentences(query: &str, min_words: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = query.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let end = matches!(c, '.' | '?' | '!' | ';')
            && chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        if end {
            out.push(std::mem::take(&mut cur));
        }
    }
    out.push(cur);
    let out: Vec<String> = out
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| s.split_whitespace().count() >= min_words)
        .collect();
    if out.len() < 2 { Vec::new() } else { out }
}

/// An identifier-looking query token: `snake_case`, `CamelCase` (inner capital) or a path.
pub fn identifier_tokens(query: &str) -> Vec<String> {
    query
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .flat_map(|t| t.split("::"))
        .filter(|t| {
            let t = t.trim_matches(':');
            t.len() > 2
                && (t.contains('_') && t.chars().any(|c| c.is_alphabetic())
                    || t.chars().skip(1).any(|c| c.is_uppercase())
                        && t.chars().any(|c| c.is_lowercase()))
        })
        .map(|t| t.trim_matches(':').to_string())
        .collect()
}

pub struct SearchParams<'a> {
    pub query: &'a str,
    pub query_vector: Option<&'a [f32]>,
    /// Vectors of the query's individual sentences (see [`sentences`]), fused at
    /// `sentence_weight`.
    pub sentence_vectors: &'a [Vec<f32>],
    pub filters: &'a Filters,
    pub top_k: usize,
    pub config: &'a SearchConfig,
}

/// Runs the hybrid pipeline on `snap` (without rerank; see [`rerank`]).
pub fn search(snap: &Snapshot, lexical: &Lexical, p: &SearchParams) -> anyhow::Result<Outcome> {
    let mut notes = Vec::new();
    let admit = Arc::new(Admit::new(snap, p.filters, &mut notes)?);
    let admits = |id: u64| admit.admits(id);
    let k = p.config.candidates.max(p.top_k);
    let vector_hits: Vec<(u64, f32)> = match p.query_vector {
        Some(q) if p.config.vector_weight <= 0.0 && snap.vectors.dim() == q.len() => Vec::new(),
        Some(q) if snap.vectors.dim() == q.len() => {
            owners(k, &snap.items, |n| snap.vectors.search(q, n, admits))?
        }
        Some(_) => {
            notes.push("query vector dimension does not match index; lexical only".into());
            Vec::new()
        }
        None => Vec::new(),
    };
    let doc_hits: Vec<(u64, f32)> = match p.query_vector {
        Some(q)
            if p.config.doc_weight > 0.0
                && !p.filters.code_only
                && snap.doc_vectors.dim() == q.len() =>
        {
            owners(k, &snap.items, |n| snap.doc_vectors.search(q, n, admits))?
        }
        _ => Vec::new(),
    };
    let mut sentence_hits: Vec<Vec<(u64, f32)>> = Vec::new();
    for v in p
        .sentence_vectors
        .iter()
        .filter(|v| v.len() == snap.vectors.dim())
    {
        sentence_hits.push(owners(k, &snap.items, |n| {
            snap.vectors.search(v, n, admits)
        })?);
    }
    let idents = identifier_tokens(p.query);
    let lex_weight = if idents.is_empty() {
        p.config.lexical_weight
    } else {
        p.config.identifier_lexical_weight
    };
    // A list weighted 0 contributes no candidates at all, except for items awaiting a vector
    // (their files not yet embedded with this model), which only a keyword search can find.
    let (lexical_hits, lex_weight): (Vec<(u64, f32)>, f32) = if !snap.lexical_current {
        // Not in step with the items (see `Snapshot::lexical_current`).
        (Vec::new(), lex_weight)
    } else if lex_weight > 0.0 {
        let hits = owners(k, &snap.items, |n| {
            let admit = admit.clone();
            lexical.search(&snap.searcher, p.query, n, move |id| admit.admits(id))
        })?;
        (hits, lex_weight)
    } else if snap.vectors.len() < snap.items.len() {
        let hits = owners(k, &snap.items, |n| {
            let (admit, vectors) = (admit.clone(), snap.vectors.clone());
            lexical.search(&snap.searcher, p.query, n, move |id| {
                admit.admits(id) && !vectors.contains(id)
            })
        })?;
        (hits, 1.0)
    } else {
        (Vec::new(), lex_weight)
    };

    // Per owner: fused score, best similarity, and the item with the largest single
    // contribution (the hit's row). Each list holds an owner once, so contributions add up
    // across lists, never across an owner's passages.
    let mut fused: HashMap<OwnerKey, Fused> = HashMap::new();
    let lists = [
        (&vector_hits, p.config.vector_weight, true),
        (&doc_hits, p.config.doc_weight, true),
        (&lexical_hits, lex_weight, false),
    ]
    .into_iter()
    .chain(
        sentence_hits
            .iter()
            .map(|h| (h, p.config.sentence_weight, false)),
    );
    for (hits, weight, similar) in lists {
        if weight <= 0.0 {
            continue;
        }
        for (rank, (id, sim)) in hits.iter().enumerate() {
            let Some(row) = snap.items.get(id) else {
                continue;
            };
            let contribution = weight / (p.config.rrf_k + rank as f32 + 1.0);
            let e = fused.entry(owner_key(&row.item)).or_insert(Fused {
                score: 0.0,
                similarity: None,
                best: (0.0, row),
            });
            e.score += contribution;
            if similar {
                e.similarity = Some(e.similarity.map_or(*sim, |s| s.max(*sim)));
            }
            if contribution > e.best.0 {
                e.best = (contribution, row);
            }
        }
    }

    let mut hits: Vec<Hit> = fused
        .into_values()
        .map(|f| {
            let row = f.best.1;
            let it = &row.item;
            let mut score = f.score;
            if it.is_test {
                score *= p.config.test_weight;
            }
            if p.config.exact_identifier_first
                && idents
                    .iter()
                    .any(|t| t == &it.name || t == &it.qualified_name)
            {
                score += 10.0;
            }
            Hit {
                row: row.clone(),
                score,
                similarity: f.similarity,
            }
        })
        .collect();
    // Deterministic order: score, then path/line.
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.row.item.rel_path.cmp(&b.row.item.rel_path))
            .then_with(|| a.row.item.line_start.cmp(&b.row.item.line_start))
    });
    Ok(Outcome {
        hits,
        stale: !snap.stale.is_empty(),
        notes,
    })
}

/// One owner's fusion state.
struct Fused<'a> {
    score: f32,
    similarity: Option<f32>,
    best: (f32, &'a Arc<ItemRow>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_split() {
        assert!(sentences("copy a directory tree recursively", 4).is_empty());
        let s = sentences(
            "I need the current time in seconds. Is there already something for that? e.g. now.",
            4,
        );
        assert_eq!(
            s,
            vec![
                "I need the current time in seconds.",
                "Is there already something for that?"
            ]
        );
    }

    #[test]
    fn identifier_detection() {
        assert_eq!(
            identifier_tokens("where is u64_to_sql used"),
            vec!["u64_to_sql"]
        );
        assert_eq!(
            identifier_tokens("RetryReader and std::io::Read"),
            vec!["RetryReader"]
        );
        assert!(identifier_tokens("recursively copy a directory").is_empty());
    }
}
