//! Knowledge graph built with graphify crates over wikilinks, front matter, and IDF-weighted journal co-occurrence.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::Context;
use graphify_analyze::{graph_diff, pagerank, surprising_connections};
use graphify_cluster::cluster_graph;
use graphify_core::confidence::Confidence;
use graphify_core::graph::KnowledgeGraph;
use graphify_core::model::{GraphEdge, GraphNode, NodeType};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use walkdir::WalkDir;

use crate::commitments::{self, AccountabilityStats};
use crate::index::open_readonly_immutable;
use crate::markdown::{
    self, FrontMatter, extract_wikilinks, first_h1, format_date, journal_date_days,
    parse_front_matter, today_days,
};
use crate::paths::Paths;

const META_DOCS: &[&str] = &[
    "core",
    "commitments",
    "decisions",
    "money",
    "growth",
    "manual",
];
const COLD_DAYS: i64 = 14;
const SNAPSHOT_KEEP_DAYS: i64 = 35;
const INCLUDE_ARCHIVE: bool = true;

const GRAPH_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS graph_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    updated INTEGER NOT NULL,
    graph_json TEXT NOT NULL,
    communities_json TEXT NOT NULL,
    aliases_json TEXT NOT NULL,
    mentions_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS graph_snapshots (
    day TEXT PRIMARY KEY,
    graph_json TEXT NOT NULL
);";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct MentionInfo {
    pub last_day: Option<i64>,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Neighbor {
    pub id: String,
    pub label: String,
    pub relation: String,
    pub confidence: String,
    pub weight: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelatedReport {
    pub id: String,
    pub label: String,
    pub community: Option<usize>,
    pub neighbors: Vec<Neighbor>,
    pub community_peers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RankedEntity {
    pub id: String,
    pub label: String,
    pub score: f64,
    pub degree: usize,
    pub in_core: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColdGoal {
    pub id: String,
    pub label: String,
    pub days_since: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WeekDiff {
    pub baseline_day: String,
    pub nodes_added: usize,
    pub nodes_removed: usize,
    pub edges_added: usize,
    pub edges_removed: usize,
    pub added_nodes: Vec<String>,
    pub removed_nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SurpriseLink {
    pub source: String,
    pub target: String,
    pub relation: String,
    pub source_community: usize,
    pub target_community: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FactsReport {
    pub day: String,
    pub accountability: AccountabilityStats,
    pub pagerank: Vec<RankedEntity>,
    pub core_missing_from_top: Vec<String>,
    pub cold_goals: Vec<ColdGoal>,
    pub week_diff: Option<WeekDiff>,
    pub surprises: Vec<SurpriseLink>,
    pub spending: Option<crate::ingest::bank::SpendingSummary>,
}

struct Page {
    rel_path: String,
    id: String,
    label: String,
    fm: FrontMatter,
    body: String,
}

struct StoredState {
    graph: KnowledgeGraph,
    communities: HashMap<usize, Vec<String>>,
    aliases: HashMap<String, String>,
    mentions: HashMap<String, MentionInfo>,
}

/// Rebuild the knowledge graph and save today's snapshot in `p.index_db`.
pub fn update(p: &Paths) -> anyhow::Result<()> {
    update_on(p, today_days())
}

/// Rebuild the knowledge graph for `today` (pure day input for deterministic tests/snapshots).
pub fn update_on(p: &Paths, today: i64) -> anyhow::Result<()> {
    if let Some(parent) = p.index_db.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let conn = Connection::open(&p.index_db)
        .with_context(|| format!("opening index {}", p.index_db.display()))?;
    conn.execute_batch(GRAPH_SCHEMA)?;

    let (pages, journals) = scan_memory(&p.memory)?;
    let mut kg = KnowledgeGraph::new();
    let mut aliases: HashMap<String, String> = HashMap::new();
    let mut stem_candidates: HashMap<String, Vec<String>> = HashMap::new();
    let mut match_terms: HashMap<String, HashSet<String>> = HashMap::new();

    for page in &pages {
        kg.add_node(GraphNode {
            id: page.id.clone(),
            label: page.label.clone(),
            source_file: page.rel_path.clone(),
            source_location: None,
            node_type: node_type_for(&page.id),
            community: None,
            extra: HashMap::new(),
        })
        .map_err(|e| anyhow::anyhow!("adding node {}: {e}", page.id))?;
        aliases.insert(page.id.clone(), page.id.clone());
        aliases.insert(page.label.to_lowercase(), page.id.clone());
        if let Some(stem) = page.id.rsplit('/').next() {
            stem_candidates
                .entry(stem.to_string())
                .or_default()
                .push(page.id.clone());
            if is_trackable_entity(&page.id) && stem.chars().count() >= 3 {
                match_terms
                    .entry(page.id.clone())
                    .or_default()
                    .insert(stem.to_string());
            }
        }
        for alias in &page.fm.aliases {
            let norm = alias.trim().to_lowercase();
            if !norm.is_empty() {
                aliases.insert(norm.clone(), page.id.clone());
                if is_trackable_entity(&page.id) && norm.chars().count() >= 3 {
                    match_terms.entry(page.id.clone()).or_default().insert(norm);
                }
            }
        }
    }
    for (stem, ids) in stem_candidates {
        if ids.len() == 1 {
            aliases.entry(stem).or_insert_with(|| ids[0].clone());
        }
    }

    let mut edges: BTreeMap<(String, String, String), (Confidence, f64, String)> = BTreeMap::new();
    let mut tag_pages: HashMap<String, Vec<String>> = HashMap::new();
    let mut add_edge = |src: &str, tgt: &str, rel: &str, conf: Confidence, w: f64, file: &str| {
        if src == tgt {
            return;
        }
        let (a, b) = if src < tgt { (src, tgt) } else { (tgt, src) };
        let key = (a.to_string(), b.to_string(), rel.to_string());
        let entry = edges
            .entry(key)
            .or_insert_with(|| (conf.clone(), 0.0, file.to_string()));
        entry.1 += w;
    };

    for page in &pages {
        for raw in extract_wikilinks(&page.body) {
            let tgt = ensure_target(&mut kg, &mut aliases, &raw);
            add_edge(&page.id, &tgt, "links_to", Confidence::Extracted, 1.0, &page.rel_path);
        }
        let fm_targets = page
            .fm
            .people
            .iter()
            .chain(page.fm.sender.iter())
            .chain(page.fm.domain.iter())
            .chain(page.fm.project.iter())
            .chain(page.fm.related.iter());
        for raw in fm_targets {
            let tgt = ensure_target(&mut kg, &mut aliases, raw);
            add_edge(&page.id, &tgt, "mentions", Confidence::Extracted, 0.8, &page.rel_path);
        }
        for tag in &page.fm.tags {
            let norm = tag.trim().to_lowercase();
            if !norm.is_empty() {
                tag_pages.entry(norm).or_default().push(page.id.clone());
            }
        }
    }

    for (tag, ids) in tag_pages {
        let unique: BTreeSet<String> = ids.into_iter().collect();
        if unique.len() < 2 {
            continue;
        }
        let tag_id = format!("tag/{tag}");
        if kg.get_node(&tag_id).is_none() {
            let _ = kg.add_node(GraphNode {
                id: tag_id.clone(),
                label: tag,
                source_file: String::new(),
                source_location: None,
                node_type: NodeType::Concept,
                community: None,
                extra: HashMap::new(),
            });
        }
        for id in unique {
            add_edge(&id, &tag_id, "tagged", Confidence::Extracted, 0.5, "");
        }
    }

    let mut mentions: HashMap<String, MentionInfo> = HashMap::new();
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    let mut journal_sets: Vec<(String, BTreeSet<String>)> = Vec::new();
    for (rel_path, day, content) in &journals {
        let mut found = BTreeSet::new();
        for raw in extract_wikilinks(content) {
            if let Some(id) = resolve_alias(&aliases, &raw) {
                found.insert(id);
            }
        }
        let lower = content.to_lowercase();
        for (entity_id, terms) in &match_terms {
            if terms.iter().any(|t| contains_word(&lower, t)) {
                found.insert(entity_id.clone());
            }
        }
        for id in &found {
            let info = mentions.entry(id.clone()).or_default();
            info.count += 1;
            info.last_day = Some(info.last_day.map_or(*day, |prev| prev.max(*day)));
            *doc_freq.entry(id.clone()).or_default() += 1;
        }
        journal_sets.push((rel_path.clone(), found));
    }

    let n = journals.len() as f64;
    let idf = |id: &str| {
        let df = doc_freq.get(id).copied().unwrap_or(0) as f64;
        ((n + 1.0) / (df + 1.0)).ln() + 1.0
    };
    for (rel_path, set) in journal_sets {
        let list: Vec<&String> = set.iter().collect();
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                let w = idf(list[i]) * idf(list[j]);
                add_edge(list[i], list[j], "co_occurs", Confidence::Inferred, w, &rel_path);
            }
        }
    }

    for ((src, tgt, rel), (confidence, weight, source_file)) in edges {
        let score = confidence.default_score();
        kg.add_edge(GraphEdge {
            source: src,
            target: tgt,
            relation: rel,
            confidence,
            confidence_score: score,
            source_file,
            source_location: None,
            weight,
            provenance: None,
            extra: HashMap::new(),
        })
        .map_err(|e| anyhow::anyhow!("adding edge: {e}"))?;
    }

    let communities = cluster_graph(&mut kg);
    for (&cid, members) in &communities {
        for nid in members {
            if let Some(node) = kg.get_node_mut(nid) {
                node.community = Some(cid);
            }
        }
    }

    let graph_json = serde_json::to_string(&kg.to_node_link_json())?;
    let communities_json = serde_json::to_string(&communities)?;
    let aliases_json = serde_json::to_string(&aliases)?;
    let mentions_json = serde_json::to_string(&mentions)?;
    conn.execute(
        "INSERT OR REPLACE INTO graph_state (id, updated, graph_json, communities_json, aliases_json, mentions_json)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
        params![today, graph_json, communities_json, aliases_json, mentions_json],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO graph_snapshots (day, graph_json) VALUES (?1, ?2)",
        params![format_date(today), graph_json],
    )?;
    conn.execute(
        "DELETE FROM graph_snapshots WHERE day < ?1",
        params![format_date(today - SNAPSHOT_KEEP_DAYS)],
    )?;
    Ok(())
}

/// Look up direct graph neighbors and community peers for `entity` (read-only).
pub fn related(p: &Paths, entity: &str) -> anyhow::Result<Option<RelatedReport>> {
    let Some(state) = load_state(&p.index_db)? else {
        return Ok(None);
    };
    let Some(id) = find_entity(&state.graph, &state.aliases, entity) else {
        return Ok(None);
    };
    let node = state.graph.get_node(&id).expect("resolved node exists");
    let mut neighbors = Vec::new();
    let mut neighbor_ids = HashSet::new();
    for (src, tgt, edge) in state.graph.edges_with_endpoints() {
        let other = if src == id {
            tgt
        } else if tgt == id {
            src
        } else {
            continue;
        };
        let label = state
            .graph
            .get_node(other)
            .map_or_else(|| other.to_string(), |n| n.label.clone());
        neighbor_ids.insert(other.to_string());
        neighbors.push(Neighbor {
            id: other.to_string(),
            label,
            relation: edge.relation.clone(),
            confidence: edge.confidence.to_string(),
            weight: edge.weight,
        });
    }
    neighbors.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.id.cmp(&b.id)));

    let community_peers = node
        .community
        .and_then(|cid| state.communities.get(&cid))
        .map(|members| {
            members
                .iter()
                .filter(|m| m.as_str() != id && !neighbor_ids.contains(m.as_str()))
                .take(5)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    Ok(Some(RelatedReport {
        id,
        label: node.label.clone(),
        community: node.community,
        neighbors,
        community_peers,
    }))
}

/// Compute combined accountability and graph facts for `today` (read-only).
pub fn facts(p: &Paths, today: i64) -> anyhow::Result<FactsReport> {
    let accountability = commitments::stats_for_memory(&p.memory, today)?;
    let core_path = p.memory.join("core.md");
    let core_text = if core_path.is_file() {
        fs::read_to_string(&core_path).unwrap_or_default()
    } else {
        String::new()
    };

    let spending = crate::ingest::bank::spending_summary(&p.memory, today)?;
    let Some(state) = load_state(&p.index_db)? else {
        return Ok(FactsReport {
            day: format_date(today),
            accountability,
            pagerank: Vec::new(),
            core_missing_from_top: Vec::new(),
            cold_goals: Vec::new(),
            week_diff: None,
            surprises: Vec::new(),
            spending,
        });
    };

    let core_entities = entities_in_core(&state, &core_text);
    let ranked_raw = pagerank(&state.graph, state.graph.node_count().max(1), 0.85, 100);
    let ranked: Vec<RankedEntity> = ranked_raw
        .into_iter()
        .filter(|n| is_fact_entity(&n.id))
        .take(20)
        .map(|n| RankedEntity {
            in_core: core_entities.contains(&n.id),
            id: n.id,
            label: n.label,
            score: n.score,
            degree: n.degree,
        })
        .collect();
    let top_10: HashSet<&str> = ranked.iter().take(10).map(|r| r.id.as_str()).collect();
    let mut core_missing_from_top: Vec<String> = core_entities
        .iter()
        .filter(|id| is_fact_entity(id) && !top_10.contains(id.as_str()))
        .cloned()
        .collect();
    core_missing_from_top.sort();

    let mut cold_goals = Vec::new();
    for node in state.graph.nodes() {
        let tracked = core_entities.contains(&node.id)
            || node.id.starts_with("projects/")
            || node.id.starts_with("domains/");
        if !tracked || !is_fact_entity(&node.id) {
            continue;
        }
        let days_since = state
            .mentions
            .get(&node.id)
            .and_then(|m| m.last_day)
            .map(|d| (today - d).max(0));
        if days_since.is_none_or(|d| d >= COLD_DAYS) {
            cold_goals.push(ColdGoal {
                id: node.id.clone(),
                label: node.label.clone(),
                days_since,
            });
        }
    }
    cold_goals.sort_by(|a, b| match (a.days_since, b.days_since) {
        (None, None) => a.id.cmp(&b.id),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(x), Some(y)) => y.cmp(&x).then_with(|| a.id.cmp(&b.id)),
    });

    let week_diff = compute_week_diff(&p.index_db, &state.graph, today)?;
    let surprises = surprising_connections(&state.graph, &state.communities, 20)
        .into_iter()
        .filter(|s| is_fact_entity(&s.source) && is_fact_entity(&s.target))
        .take(5)
        .map(|s| SurpriseLink {
            source: s.source,
            target: s.target,
            relation: s.relation,
            source_community: s.source_community,
            target_community: s.target_community,
        })
        .collect();

    Ok(FactsReport {
        day: format_date(today),
        accountability,
        pagerank: ranked,
        core_missing_from_top,
        cold_goals,
        week_diff,
        surprises,
        spending,
    })
}

pub fn format_related(r: &RelatedReport) -> String {
    let mut out = vec![format!(
        "{} ({}){}",
        r.label,
        r.id,
        r.community
            .map_or_else(String::new, |c| format!(" [community {c}]"))
    )];
    if r.neighbors.is_empty() {
        out.push("No direct links.".into());
    } else {
        out.push("Neighbors:".into());
        for n in &r.neighbors {
            out.push(format!(
                "- {} ({}) -- {} [{}, w={:.2}]",
                n.label, n.id, n.relation, n.confidence, n.weight
            ));
        }
    }
    if !r.community_peers.is_empty() {
        out.push(format!("Same community: {}", r.community_peers.join(", ")));
    }
    out.join("\n")
}

pub fn format_facts(r: &FactsReport) -> String {
    let today = markdown::parse_date(&r.day).unwrap_or_else(today_days);
    let mut out = vec![commitments::format_stats(&r.accountability, today)];
    if let Some(sp) = &r.spending {
        out.push(format!(
            "Observed spending (30d): {} tx | in +{:.2} {} | out -{:.2} {} | net {:+.2} {}",
            sp.tx_count_30d, sp.inflow_30d, sp.currency, sp.outflow_30d, sp.currency, sp.net_30d, sp.currency
        ));
        for (merchant, amount) in &sp.top_merchants_30d {
            out.push(format!("- {merchant}: -{amount:.2} {}", sp.currency));
        }
    }
    if !r.pagerank.is_empty() {
        out.push("Graph PageRank (top 10):".into());
        for e in r.pagerank.iter().take(10) {
            let core_flag = if e.in_core { "core" } else { "not-in-core" };
            out.push(format!(
                "- {} ({}) score={:.4} deg={} [{}]",
                e.label, e.id, e.score, e.degree, core_flag
            ));
        }
    }
    if !r.core_missing_from_top.is_empty() {
        out.push(format!(
            "Declared in core.md outside top 10 PageRank: {}",
            r.core_missing_from_top.join(", ")
        ));
    }
    if !r.cold_goals.is_empty() {
        out.push("Cold goals (14+ days unmentioned in journal):".into());
        for g in &r.cold_goals {
            let age = g
                .days_since
                .map_or_else(|| "never".into(), |d| format!("{d}d"));
            out.push(format!("- {} ({}) last={}", g.label, g.id, age));
        }
    }
    if let Some(d) = &r.week_diff {
        out.push(format!(
            "Graph diff vs {}: +{} -{} nodes | +{} -{} edges",
            d.baseline_day, d.nodes_added, d.nodes_removed, d.edges_added, d.edges_removed
        ));
        if !d.added_nodes.is_empty() {
            out.push(format!("  added: {}", d.added_nodes.join(", ")));
        }
        if !d.removed_nodes.is_empty() {
            out.push(format!("  removed: {}", d.removed_nodes.join(", ")));
        }
    }
    if !r.surprises.is_empty() {
        out.push("Surprising connections:".into());
        for s in &r.surprises {
            out.push(format!(
                "- {} <-> {} ({}, c{} <-> c{})",
                s.source, s.target, s.relation, s.source_community, s.target_community
            ));
        }
    }
    out.join("\n")
}

fn scan_memory(memory: &Path) -> anyhow::Result<(Vec<Page>, Vec<(String, i64, String)>)> {
    let mut pages = Vec::new();
    let mut journals = Vec::new();
    if !memory.exists() {
        return Ok((pages, journals));
    }
    let walker = WalkDir::new(memory).into_iter().filter_entry(|entry| {
        let rel = entry.path().strip_prefix(memory).unwrap_or(entry.path());
        if rel.as_os_str().is_empty() {
            return true;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            return false;
        }
        if entry.file_type().is_dir() {
            if rel == Path::new("dossiers") {
                return false;
            }
            if !INCLUDE_ARCHIVE && rel == Path::new("archive") {
                return false;
            }
        }
        true
    });
    for entry in walker {
        let entry = entry?;
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|e| e.to_str()) != Some("md")
        {
            continue;
        }
        let rel_path = entry
            .path()
            .strip_prefix(memory)?
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(entry.path())
            .with_context(|| format!("reading {}", entry.path().display()))?;
        if let Some(day) = journal_date_days(&rel_path) {
            journals.push((rel_path, day, text));
            continue;
        }
        let id = rel_path
            .strip_suffix(".md")
            .unwrap_or(&rel_path)
            .to_lowercase();
        let lines: Vec<&str> = text.lines().collect();
        let fm = parse_front_matter(&lines);
        let stem = id.rsplit('/').next().unwrap_or(&id).to_string();
        let label = first_h1(&text, fm.body_start)
            .map(|h| h.strip_suffix(".md").unwrap_or(&h).trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or(stem);
        let body = lines[fm.body_start.min(lines.len())..].join("\n");
        pages.push(Page {
            rel_path,
            id,
            label,
            fm,
            body,
        });
    }
    Ok((pages, journals))
}

fn node_type_for(id: &str) -> NodeType {
    if id.starts_with("domains/") {
        NodeType::Namespace
    } else if id.starts_with("projects/") {
        NodeType::Package
    } else if id.starts_with("people/") {
        NodeType::Class
    } else if META_DOCS.contains(&id) {
        NodeType::Module
    } else {
        NodeType::Concept
    }
}

fn is_trackable_entity(id: &str) -> bool {
    id.starts_with("domains/") || id.starts_with("projects/") || id.starts_with("people/")
}

fn is_fact_entity(id: &str) -> bool {
    !META_DOCS.contains(&id) && !id.starts_with("tag/") && !id.starts_with("archive/")
}

fn normalize_target(raw: &str) -> String {
    let t = raw.trim().replace('\\', "/");
    let t = t.split('|').next().unwrap_or("").split('#').next().unwrap_or("");
    let t = t.trim().trim_start_matches("./");
    t.strip_suffix(".md").unwrap_or(t).trim().to_lowercase()
}

fn resolve_alias(aliases: &HashMap<String, String>, raw: &str) -> Option<String> {
    let norm = normalize_target(raw);
    if norm.is_empty() {
        return None;
    }
    aliases
        .get(&norm)
        .or_else(|| norm.rsplit('/').next().and_then(|s| aliases.get(s)))
        .cloned()
}

fn ensure_target(kg: &mut KnowledgeGraph, aliases: &mut HashMap<String, String>, raw: &str) -> String {
    if let Some(id) = resolve_alias(aliases, raw) {
        return id;
    }
    let norm = normalize_target(raw);
    let label = norm.rsplit('/').next().unwrap_or(&norm).to_string();
    if kg.get_node(&norm).is_none() {
        let _ = kg.add_node(GraphNode {
            id: norm.clone(),
            label,
            source_file: String::new(),
            source_location: None,
            node_type: NodeType::Concept,
            community: None,
            extra: HashMap::new(),
        });
    }
    aliases.entry(norm.clone()).or_insert_with(|| norm.clone());
    norm
}

fn contains_word(haystack_lower: &str, needle_lower: &str) -> bool {
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(needle_lower) {
        let at = start + offset;
        let end = at + needle_lower.len();
        let before_ok = haystack_lower[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = at + needle_lower.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn find_entity(kg: &KnowledgeGraph, aliases: &HashMap<String, String>, query: &str) -> Option<String> {
    let norm = normalize_target(query);
    if norm.is_empty() {
        return None;
    }
    if kg.get_node(&norm).is_some() {
        return Some(norm);
    }
    if let Some(id) = aliases.get(&norm)
        && kg.get_node(id).is_some()
    {
        return Some(id.clone());
    }
    let matches: Vec<String> = kg
        .nodes()
        .into_iter()
        .filter(|n| n.id.contains(&norm) || n.label.to_lowercase().contains(&norm))
        .map(|n| n.id.clone())
        .collect();
    (matches.len() == 1).then(|| matches[0].clone())
}

fn entities_in_core(state: &StoredState, core_text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for raw in extract_wikilinks(core_text) {
        if let Some(id) = resolve_alias(&state.aliases, &raw) {
            out.insert(id);
        }
    }
    let lower = core_text.to_lowercase();
    for node in state.graph.nodes() {
        if is_trackable_entity(&node.id)
            && let Some(stem) = node.id.rsplit('/').next()
            && stem.chars().count() >= 3
            && contains_word(&lower, stem)
        {
            out.insert(node.id.clone());
        }
    }
    out
}

fn load_state(index_db: &Path) -> anyhow::Result<Option<StoredState>> {
    if !index_db.exists() {
        return Ok(None);
    }
    let conn = open_readonly_immutable(index_db)?;
    let has_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='graph_state'",
            [],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if !has_table {
        return Ok(None);
    }
    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT graph_json, communities_json, aliases_json, mentions_json FROM graph_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((graph_json, communities_json, aliases_json, mentions_json)) = row else {
        return Ok(None);
    };
    let val: Value = serde_json::from_str(&graph_json)?;
    let graph = KnowledgeGraph::from_node_link_json(&val)
        .map_err(|e| anyhow::anyhow!("loading knowledge graph: {e}"))?;
    let communities = serde_json::from_str(&communities_json)?;
    let aliases = serde_json::from_str(&aliases_json)?;
    let mentions = serde_json::from_str(&mentions_json)?;
    Ok(Some(StoredState {
        graph,
        communities,
        aliases,
        mentions,
    }))
}

fn compute_week_diff(
    index_db: &Path,
    current: &KnowledgeGraph,
    today: i64,
) -> anyhow::Result<Option<WeekDiff>> {
    let conn = open_readonly_immutable(index_db)?;
    let target = format_date(today - 7);
    let today_s = format_date(today);
    let row: Option<(String, String)> = match conn
        .query_row(
            "SELECT day, graph_json FROM graph_snapshots WHERE day <= ?1 ORDER BY day DESC LIMIT 1",
            params![target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    {
        Some(found) => Some(found),
        None => conn
            .query_row(
                "SELECT day, graph_json FROM graph_snapshots WHERE day < ?1 ORDER BY day ASC LIMIT 1",
                params![today_s],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
    };
    let Some((baseline_day, old_json)) = row else {
        return Ok(None);
    };
    let old_val: Value = serde_json::from_str(&old_json)?;
    let old_kg = KnowledgeGraph::from_node_link_json(&old_val)
        .map_err(|e| anyhow::anyhow!("loading snapshot {baseline_day}: {e}"))?;
    let diff = graph_diff(&old_kg, current);
    let str_vec = |key: &str| {
        let mut v: Vec<String> = diff
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        v.sort();
        v
    };
    let sum = diff.get("summary");
    let count = |k: &str| sum.and_then(|s| s.get(k)).and_then(Value::as_u64).unwrap_or(0) as usize;
    Ok(Some(WeekDiff {
        baseline_day,
        nodes_added: count("nodes_added"),
        nodes_removed: count("nodes_removed"),
        edges_added: count("edges_added"),
        edges_removed: count("edges_removed"),
        added_nodes: str_vec("added_nodes"),
        removed_nodes: str_vec("removed_nodes"),
    }))
}
