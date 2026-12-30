//! Local bank transaction CSV/OFX importer and observed 30-day spending summary.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::Context;
use serde::Serialize;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::archive::ArchiveItem;
use crate::ingest::config::BankConfig;
use crate::ingest::discord::parse_delimited;
use crate::markdown::{days_from_civil, format_date, parse_date};
use crate::paths::Paths;
use crate::scrub::scrub;

#[derive(Debug, Clone)]
pub struct BankTx {
    pub date: String,
    pub amount: f64,
    pub label: String,
    pub currency: String,
    pub external_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpendingSummary {
    pub tx_count_30d: usize,
    pub inflow_30d: f64,
    pub outflow_30d: f64,
    pub net_30d: f64,
    pub currency: String,
    pub top_merchants_30d: Vec<(String, f64)>,
}

/// Parse a CSV, OFX, or QFX bank statement into scrubbed transactions.
pub fn parse_file(path: &Path) -> anyhow::Result<Vec<BankTx>> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_ofx = matches!(ext.as_str(), "ofx" | "qfx")
        || raw.contains("<STMTTRN>")
        || raw.contains("OFXHEADER:");
    let txs = if is_ofx {
        parse_ofx(&raw)
    } else {
        parse_csv(&raw)
    };
    Ok(txs)
}

/// Import one CSV/OFX file into immutable `archive/bank/` records.
pub fn import_file(path: &Path) -> anyhow::Result<Vec<ArchiveItem>> {
    let txs = parse_file(path)?;
    Ok(txs
        .into_iter()
        .map(|tx| ArchiveItem {
            source: "bank".into(),
            external_id: tx.external_id,
            date: tx.date.clone(),
            sender: Some(tx.label.clone()),
            recipients: Vec::new(),
            subject: format!("{} {:+.2} {} {}", tx.date, tx.amount, tx.currency, tx.label),
            thread: None,
            people: Vec::new(),
            tags: vec!["bank".into()],
            body: format!(
                "Date: {}\nAmount: {:+.2} {}\nMerchant: {}",
                tx.date, tx.amount, tx.currency, tx.label
            ),
            attachments: Vec::new(),
        })
        .collect())
}

/// Scan the configured inbox directory (default `<data>/inbox/bank`) for `.csv`, `.ofx`, `.qfx`.
pub fn fetch_inbox(p: &Paths, cfg: &BankConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let dir = cfg
        .inbox_dir
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| p.data.join("inbox").join("bank"));
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if path.is_file() && matches!(ext.as_str(), "csv" | "ofx" | "qfx") {
            files.push(path);
        }
    }
    files.sort();
    let mut out = Vec::new();
    for f in files {
        out.extend(import_file(&f)?);
    }
    Ok(out)
}

/// Compute observed 30-day cash flow from archived bank transactions.
pub fn spending_summary(memory_root: &Path, today: i64) -> anyhow::Result<Option<SpendingSummary>> {
    let dir = memory_root.join("archive").join("bank");
    if !dir.is_dir() {
        return Ok(None);
    }
    let cutoff = today - 30;
    let mut count = 0usize;
    let mut inflow = 0.0f64;
    let mut outflow = 0.0f64;
    let mut currency = "EUR".to_string();
    let mut by_merchant: HashMap<String, f64> = HashMap::new();

    for entry in WalkDir::new(&dir) {
        let entry = entry?;
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|e| e.to_str()) != Some("md")
        {
            continue;
        }
        let text = match fs::read_to_string(entry.path()) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let mut tx_day: Option<i64> = None;
        let mut amount: Option<f64> = None;
        let mut merchant: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if tx_day.is_none()
                && let Some(val) = trimmed.strip_prefix("date:")
            {
                let clean = val.trim().trim_matches('"').trim_matches('\'');
                tx_day = parse_date(clean);
            } else if let Some(val) = trimmed.strip_prefix("Amount:") {
                let mut parts = val.split_whitespace();
                if let Some(num) = parts.next() {
                    amount = num.replace(',', ".").parse::<f64>().ok();
                }
                if let Some(cur) = parts.next() {
                    currency = cur.to_string();
                }
            } else if let Some(val) = trimmed.strip_prefix("Merchant:") {
                let m = val.trim();
                if !m.is_empty() {
                    merchant = Some(m.to_string());
                }
            }
        }
        let (Some(day), Some(amt)) = (tx_day, amount) else {
            continue;
        };
        if day < cutoff || day > today {
            continue;
        }
        count += 1;
        if amt >= 0.0 {
            inflow += amt;
        } else {
            let spend = -amt;
            outflow += spend;
            let key = merchant.unwrap_or_else(|| "unknown".into());
            *by_merchant.entry(key).or_default() += spend;
        }
    }

    if count == 0 {
        return Ok(None);
    }
    let mut top: Vec<(String, f64)> = by_merchant.into_iter().collect();
    top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(5);

    Ok(Some(SpendingSummary {
        tx_count_30d: count,
        inflow_30d: inflow,
        outflow_30d: outflow,
        net_30d: inflow - outflow,
        currency,
        top_merchants_30d: top,
    }))
}

fn parse_ofx(raw: &str) -> Vec<BankTx> {
    let currency = extract_ofx_tag(raw, "CURDEF")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "EUR".into());
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("<STMTTRN>") {
        let after = &rest[start + "<STMTTRN>".len()..];
        let end = after
            .find("</STMTTRN>")
            .or_else(|| after.find("<STMTTRN>"))
            .unwrap_or(after.len());
        let block = &after[..end];
        rest = &after[end..];

        let date_raw = extract_ofx_tag(block, "DTPOSTED").unwrap_or_default();
        let Some(date) = parse_tx_date(&date_raw) else {
            continue;
        };
        let amt_raw = extract_ofx_tag(block, "TRNAMT").unwrap_or_default();
        let Some(amount) = parse_amount(&amt_raw) else {
            continue;
        };
        let name = extract_ofx_tag(block, "NAME").unwrap_or_default();
        let memo = extract_ofx_tag(block, "MEMO").unwrap_or_default();
        let raw_label = match (name.is_empty(), memo.is_empty()) {
            (false, false) if name != memo => format!("{name} — {memo}"),
            (false, _) => name,
            (true, false) => memo,
            (true, true) => "transaction".into(),
        };
        let (label, _) = scrub(&raw_label);
        let fitid = extract_ofx_tag(block, "FITID").unwrap_or_default();
        let external_id = if !fitid.is_empty() {
            format!("ofx-{fitid}")
        } else {
            tx_hash(&date, amount, &label)
        };
        out.push(BankTx {
            date,
            amount,
            label,
            currency: currency.clone(),
            external_id,
        });
    }
    out
}

fn extract_ofx_tag(block: &str, tag: &str) -> Option<String> {
    let needle = format!("<{tag}>");
    let idx = block.find(&needle)?;
    let val = &block[idx + needle.len()..];
    let end = val.find(['<', '\r', '\n']).unwrap_or(val.len());
    let cleaned = val[..end].trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn parse_csv(raw: &str) -> Vec<BankTx> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let first_line = text.lines().next().unwrap_or("");
    let delim = if first_line.matches(';').count() >= first_line.matches(',').count()
        && first_line.contains(';')
    {
        ';'
    } else if first_line.contains('\t') && !first_line.contains(',') {
        '\t'
    } else {
        ','
    };
    let rows = parse_delimited(text, delim);
    if rows.len() < 2 {
        return Vec::new();
    }
    let headers: Vec<String> = rows[0]
        .iter()
        .map(|h| normalize_header(h))
        .collect();
    let find = |keys: &[&str]| headers.iter().position(|h| keys.iter().any(|k| h == k));

    let date_i = find(&["date", "date operation", "date valeur", "booking date"]);
    let label_i = find(&[
        "libelle",
        "label",
        "description",
        "merchant",
        "payee",
        "name",
        "motif",
    ]);
    let amount_i = find(&["montant", "amount"]);
    let debit_i = find(&["debit"]);
    let credit_i = find(&["credit"]);
    let currency_i = find(&["devise", "currency"]);

    let (Some(di), Some(li)) = (date_i, label_i) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_counts: HashMap<String, usize> = HashMap::new();
    for row in rows.into_iter().skip(1) {
        let get = |i: usize| row.get(i).map(|s| s.trim()).unwrap_or("");
        let Some(date) = parse_tx_date(get(di)) else {
            continue;
        };
        let amount = if let Some(ai) = amount_i {
            parse_amount(get(ai))
        } else {
            let debit = debit_i.and_then(|i| parse_amount(get(i))).unwrap_or(0.0);
            let credit = credit_i.and_then(|i| parse_amount(get(i))).unwrap_or(0.0);
            if debit == 0.0 && credit == 0.0 {
                None
            } else {
                Some(credit - debit.abs())
            }
        };
        let Some(amount) = amount else {
            continue;
        };
        let currency = currency_i
            .map(get)
            .filter(|s| !s.is_empty())
            .unwrap_or("EUR")
            .to_ascii_uppercase();
        let (label, _) = scrub(get(li));
        let base_id = tx_hash(&date, amount, &label);
        let occ = seen_counts.entry(base_id.clone()).or_default();
        *occ += 1;
        let external_id = if *occ == 1 {
            base_id
        } else {
            format!("{base_id}-{occ}")
        };
        out.push(BankTx {
            date,
            amount,
            label,
            currency,
            external_id,
        });
    }
    out
}

fn normalize_header(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'à' | 'â' => 'a',
            'ô' => 'o',
            'û' | 'ù' => 'u',
            'î' | 'ï' => 'i',
            'ç' => 'c',
            other => other,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_tx_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(p) = s.get(..10)
        && parse_date(p).is_some()
    {
        return Some(p.to_string());
    }
    // OFX YYYYMMDD
    if s.len() >= 8 && s.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
        let formatted = format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8]);
        if parse_date(&formatted).is_some() {
            return Some(formatted);
        }
    }
    // DD/MM/YYYY or DD-MM-YYYY
    let parts: Vec<&str> = s.split(['/', '-']).collect();
    if parts.len() == 3 && parts[0].len() <= 2 && parts[1].len() <= 2 && parts[2].len() == 4 {
        let d: u32 = parts[0].parse().ok()?;
        let m: u32 = parts[1].parse().ok()?;
        let y: i64 = parts[2].parse().ok()?;
        let days = days_from_civil(y, m, d)?;
        return Some(format_date(days));
    }
    None
}

fn parse_amount(raw: &str) -> Option<f64> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{00a0}' && *c != '\u{202f}')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let normalized = match (cleaned.rfind(','), cleaned.rfind('.')) {
        (Some(c), Some(d)) if c > d => cleaned.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => cleaned.replace(',', ""),
        (Some(_), None) => cleaned.replace(',', "."),
        _ => cleaned,
    };
    normalized.parse::<f64>().ok()
}

fn tx_hash(date: &str, amount: f64, label: &str) -> String {
    let d = Sha256::digest(format!("{date}|{amount:.2}|{label}").as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &d[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    format!("bank-{hex}")
}
