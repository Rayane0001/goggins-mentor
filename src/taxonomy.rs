use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
struct RawTaxonomy {
    #[serde(default)]
    tags: HashMap<String, Vec<String>>,
}

/// Maps canonical tags and user vocabulary for FTS5 query expansion.
#[derive(Debug, Default)]
pub struct Taxonomy {
    tag_to_words: HashMap<String, Vec<String>>,
    word_to_tags: HashMap<String, Vec<String>>,
}

impl Taxonomy {
    /// Loads taxonomy rules from a TOML file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading taxonomy {}", path.display()))?;
        let raw: RawTaxonomy = toml::from_str(&content)
            .with_context(|| format!("parsing taxonomy {}", path.display()))?;

        let mut tax = Self::default();
        for (tag, words) in raw.tags {
            let tag_lc = tag.trim().to_lowercase();
            if tag_lc.is_empty() {
                continue;
            }
            let entry = tax.tag_to_words.entry(tag_lc.clone()).or_default();
            for word in words {
                let word_lc = word.trim().to_lowercase();
                if word_lc.is_empty() {
                    continue;
                }
                entry.push(word_lc.clone());
                tax.word_to_tags
                    .entry(word_lc)
                    .or_default()
                    .push(tag_lc.clone());
            }
        }
        Ok(tax)
    }

    /// Expands a natural-language query into an FTS5 `MATCH` expression.
    pub fn expand(&self, query: &str) -> String {
        let mut parts = Vec::new();
        for raw_token in query.split_whitespace() {
            let clean = raw_token
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if clean.is_empty() {
                continue;
            }

            let mut terms = Vec::new();
            let mut seen = HashSet::new();
            let mut push = |term: &str| {
                if seen.insert(term.to_string()) {
                    terms.push(fts5_quote(term));
                }
            };

            push(&clean);
            if let Some(words) = self.tag_to_words.get(&clean) {
                for word in words {
                    push(word);
                }
            }
            if let Some(tags) = self.word_to_tags.get(&clean) {
                for tag in tags {
                    push(tag);
                }
            }

            if terms.len() == 1 {
                parts.push(terms.pop().unwrap());
            } else {
                parts.push(format!("({})", terms.join(" OR ")));
            }
        }
        parts.join(" AND ")
    }
}

fn fts5_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
