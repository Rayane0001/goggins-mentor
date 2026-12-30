//! Read-only RSS 2.0 and Atom feed connector.

use anyhow::Context;
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::archive::ArchiveItem;
use crate::ingest::config::RssConfig;
use crate::ingest::gmail::{parse_rfc2822_date, strip_html};
use crate::markdown::{format_date, parse_date, today_days};

/// Fetch all configured RSS/Atom feeds.
pub async fn fetch(cfg: &RssConfig) -> anyhow::Result<Vec<ArchiveItem>> {
    if cfg.feeds.is_empty() {
        return Ok(Vec::new());
    }
    let client = reqwest::Client::new();
    let mut out = Vec::new();
    for feed in &cfg.feeds {
        let xml = client
            .get(&feed.url)
            .send()
            .await
            .with_context(|| format!("fetching feed {}", feed.url))?
            .error_for_status()
            .with_context(|| format!("feed HTTP status for {}", feed.url))?
            .text()
            .await?;
        let limit = if feed.max_items == 0 {
            15
        } else {
            feed.max_items
        };
        let mut parsed = parse_feed(&feed.name, &xml);
        parsed.truncate(limit);
        out.extend(parsed);
    }
    Ok(out)
}

/// Parse RSS 2.0 (`<item>`) or Atom (`<entry>`) XML into `ArchiveItem`s.
pub fn parse_feed(feed_name: &str, xml: &str) -> Vec<ArchiveItem> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut items = Vec::new();
    let mut in_item = false;
    let mut cur_tag = String::new();

    let mut title = String::new();
    let mut link = String::new();
    let mut id = String::new();
    let mut date = String::new();
    let mut author = String::new();
    let mut body = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let local = name.as_ref().rsplit(':').next().unwrap_or(name.as_ref());
                if local == "item" || local == "entry" {
                    in_item = true;
                    title.clear();
                    link.clear();
                    id.clear();
                    date.clear();
                    author.clear();
                    body.clear();
                    cur_tag.clear();
                } else if in_item {
                    if local == "link" && link.is_empty() {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "href" {
                                link = attr.value.into_owned();
                            }
                        }
                    }
                    cur_tag = local.to_string();
                }
            }
            Ok(Event::Empty(e)) if in_item => {
                let name = e.name();
                let local = name.as_ref().rsplit(':').next().unwrap_or(name.as_ref());
                if local == "link" && link.is_empty() {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "href" {
                            link = attr.value.into_owned();
                        }
                    }
                }
            }
            Ok(Event::Text(t)) if in_item => {
                push_field(&cur_tag, t.as_ref(), &mut title, &mut link, &mut id, &mut date, &mut author, &mut body);
            }
            Ok(Event::CData(t)) if in_item => {
                push_field(&cur_tag, t.as_ref(), &mut title, &mut link, &mut id, &mut date, &mut author, &mut body);
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                let local = name.as_ref().rsplit(':').next().unwrap_or(name.as_ref());
                if (local == "item" || local == "entry") && in_item {
                    in_item = false;
                    let ext_id = if !id.is_empty() {
                        id.clone()
                    } else if !link.is_empty() {
                        link.clone()
                    } else {
                        format!("{feed_name}:{title}")
                    };
                    let norm_date = normalize_feed_date(&date);
                    let sender = if author.is_empty() {
                        Some(feed_name.to_string())
                    } else {
                        Some(author.clone())
                    };
                    let mut text = strip_html(&body);
                    if !link.is_empty() {
                        text = format!("URL: {link}\n\n{text}");
                    }
                    items.push(ArchiveItem {
                        source: "rss".into(),
                        external_id: ext_id,
                        date: norm_date,
                        sender,
                        recipients: Vec::new(),
                        subject: if title.is_empty() {
                            feed_name.to_string()
                        } else {
                            strip_html(&title)
                        },
                        thread: None,
                        people: Vec::new(),
                        tags: vec!["rss".into(), feed_name.to_ascii_lowercase()],
                        body: text.trim().to_string(),
                        attachments: Vec::new(),
                    });
                }
                cur_tag.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    items
}

#[allow(clippy::too_many_arguments)]
fn push_field(
    tag: &str,
    text: &str,
    title: &mut String,
    link: &mut String,
    id: &mut String,
    date: &mut String,
    author: &mut String,
    body: &mut String,
) {
    match tag {
        "title" if title.is_empty() => title.push_str(text),
        "link" if link.is_empty() => link.push_str(text),
        "guid" | "id" if id.is_empty() => id.push_str(text),
        "pubDate" | "published" | "updated" if date.is_empty() => date.push_str(text),
        "author" | "creator" | "name" if author.is_empty() => author.push_str(text),
        "description" | "summary" | "content" | "encoded" => {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(text);
        }
        _ => {}
    }
}

fn normalize_feed_date(raw: &str) -> String {
    let prefix = raw.trim().get(..10).unwrap_or("");
    if parse_date(prefix).is_some() {
        return prefix.to_string();
    }
    parse_rfc2822_date(raw).unwrap_or_else(|| format_date(today_days()))
}
