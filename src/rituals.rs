//! Scheduled and on-demand Coordinator rituals: weekly review and Strategist roadmap audit.

use std::fs;

use anyhow::Context;

use crate::graph;
use crate::index;
use crate::markdown::format_date;
use crate::paths::Paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ritual {
    Weekly,
    Roadmap,
    Morning,
}

impl Ritual {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "weekly" => Some(Self::Weekly),
            "roadmap" => Some(Self::Roadmap),
            "morning" => Some(Self::Morning),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Roadmap => "roadmap",
            Self::Morning => "morning",
        }
    }
}

/// Update index and graph, prepare any ritual dossier, and return the Coordinator task prompt.
pub fn prepare(p: &Paths, ritual: Ritual, today: i64) -> anyhow::Result<String> {
    index::update(p)?;
    let facts = graph::facts(p, today)?;
    let facts_text = graph::format_facts(&facts);
    let day = format_date(today);

    match ritual {
        Ritual::Morning => {
            anyhow::bail!("use show::prepare_prompt for the morning ritual")
        }
        Ritual::Weekly => {
            let pruned = crate::db::Db::open(&p.state_db)
                .ok()
                .and_then(|db| crate::skills::prune_unused(p, &db, 60).ok())
                .unwrap_or_default();
            let pruned_note = if pruned.is_empty() {
                "None.".into()
            } else {
                pruned.join(", ")
            };
            let journals = recent_journals(p, today);
            let journal_list = if journals.is_empty() {
                "None found in the last 7 days.".into()
            } else {
                journals.join("\n")
            };
            Ok(format!(
                "Weekly review for {day}.\n\
                 Goal: consolidate the last 7 days of journal entries into domains/, projects/, and people/; \
                 update the user model in core.md; fill obtained outcomes in decisions.md; \
                 update short/medium/long-term plans in growth.md; \
                 update commitment statuses in commitments.md. Report what changed and what slipped.\n\
                 Hard limits: send nothing to anyone; never write secrets, IBANs, or card numbers into memory.\n\n\
                 Unused skills removed (60d+): {pruned_note}\n\n\
                 Recent journal files:\n{journal_list}\n\n\
                 Observed facts:\n{facts_text}"
            ))
        }
        Ritual::Roadmap => {
            let rel_dossier = format!("dossiers/{day}-roadmap-audit.md");
            let dossier_path = p.memory.join(&rel_dossier);
            if let Some(dir) = dossier_path.parent() {
                fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            let mut dossier = format!("# Roadmap Audit Dossier ({day})\n\n## Observed Facts\n\n{facts_text}\n");
            for name in ["core.md", "growth.md", "decisions.md", "commitments.md", "money.md"] {
                let path = p.memory.join(name);
                if path.is_file() {
                    let body = fs::read_to_string(&path)
                        .with_context(|| format!("reading {}", path.display()))?;
                    dossier.push_str(&format!("\n## {name}\n\n{body}\n"));
                }
            }
            fs::write(&dossier_path, dossier)
                .with_context(|| format!("writing {}", dossier_path.display()))?;
            Ok(format!(
                "Roadmap audit for {day}.\n\
                 Goal: run `goggins strategist {rel_dossier}`, evaluate every goal against five-year success and observed behaviour, \
                 identify missing or conflicting goals, order priorities back from five years to this week, \
                 and rewrite core.md (and growth.md where needed) with the revised roadmap. Report the changes concisely.\n\
                 Hard limits: send nothing to anyone; keep the change confined to memory so it remains undoable."
            ))
        }
    }
}

fn recent_journals(p: &Paths, today: i64) -> Vec<String> {
    let mut out = Vec::new();
    for offset in (0..7).rev() {
        let rel = format!("journal/{}.md", format_date(today - offset));
        if p.memory.join(&rel).is_file() {
            out.push(format!("- {rel}"));
        }
    }
    out
}
