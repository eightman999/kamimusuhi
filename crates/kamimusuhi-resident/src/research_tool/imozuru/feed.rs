//! Parse feed metadata only. No external entities or includes are loaded.
use super::*;
use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use std::collections::BTreeSet;
use time::{
    OffsetDateTime,
    format_description::well_known::{Rfc2822, Rfc3339},
};

pub(super) struct Item {
    pub title: String,
    pub link: String,
    pub lead: String,
    pub date: Option<u64>,
}
#[derive(Default)]
struct Entry {
    title: String,
    link: String,
    date: String,
    updated: String,
    lead: String,
    content: String,
}
impl Entry {
    fn text(&mut self, tag: &[u8], s: &str) {
        let field = match tag {
            b"title" => &mut self.title,
            b"link" => &mut self.link,
            b"published" | b"pubDate" | b"date" => &mut self.date,
            b"updated" => &mut self.updated,
            b"description" | b"summary" => &mut self.lead,
            b"content" | b"encoded" => &mut self.content,
            _ => return,
        };
        if field.len() < 16384 {
            field.extend(s.chars().take(8192));
        }
    }
    fn finish(self, base: &Url) -> Option<Item> {
        fn stamp(s: &str) -> Option<u64> {
            let s = s.trim();
            let date = OffsetDateTime::parse(s, &Rfc3339)
                .or_else(|_| OffsetDateTime::parse(s, &Rfc2822))
                .ok()?;
            u64::try_from(date.unix_timestamp()).ok()
        }
        let href = self.link.trim();
        if href.is_empty() {
            return None;
        }
        let url = net::parse(base.join(href).ok()?.as_str()).ok()?;
        let lead = if self.lead.is_empty() {
            self.content
        } else {
            self.lead
        };
        Some(Item {
            title: one_line(&self.title).chars().take(400).collect(),
            link: url.to_string(),
            lead: one_line(&documents::plain(&lead))
                .chars()
                .take(120)
                .collect(),
            date: stamp(&self.date).or_else(|| stamp(&self.updated)),
        })
    }
}
fn href(element: &BytesStart<'_>) -> Result<Option<String>> {
    let mut link = None;
    for a in element.attributes() {
        let a = a?;
        let value = a.normalized_value(XmlVersion::Implicit1_0)?;
        match a.key.as_ref() {
            b"rel" if value != "alternate" => return Ok(None),
            b"href" => link = Some(value.into_owned()),
            _ => {}
        }
    }
    Ok(link)
}
pub(super) fn parse(doc: &Document) -> Result<Vec<Item>> {
    ensure!(doc.bytes.len() as u64 <= MAX_TEXT, "oversized feed");
    let xml = std::str::from_utf8(&doc.bytes)?.trim_start_matches('\u{feff}');
    let mut reader = Reader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut items = Vec::new();
    let mut links = BTreeSet::new();
    let mut tags = Vec::<Vec<u8>>::new();
    let mut root = false;
    let mut entry: Option<(usize, Entry)> = None;
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("feed DTD rejected"),
            Event::Start(node) => {
                let tag = node.local_name().as_ref().to_owned();
                ensure!(
                    tags.len() < 64 && tag.len() <= 256,
                    "feed depth or tag limit"
                );
                if tags.is_empty() {
                    ensure!(
                        !root && matches!(&tag[..], b"rss" | b"feed" | b"RDF"),
                        "not an RSS/Atom document"
                    );
                    root = true;
                } else if matches!(&tag[..], b"entry" | b"item") {
                    ensure!(entry.is_none(), "nested feed item");
                    entry = Some((tags.len() + 1, Entry::default()));
                } else if tag == b"link"
                    && let Some((depth, row)) = &mut entry
                    && tags.len() == *depth
                    && row.link.is_empty()
                    && let Some(target) = href(&node)?
                {
                    row.link = target
                }
                tags.push(tag);
            }
            Event::End(_) => {
                if entry
                    .as_ref()
                    .is_some_and(|(start, _)| *start == tags.len())
                {
                    let (_, row) = entry.take().context("missing item")?;
                    if let Some(item) = row.finish(&doc.url)
                        && links.insert(item.link.clone())
                    {
                        ensure!(items.len() < 500, "feed exceeds seen history capacity");
                        items.push(item);
                    }
                }
                tags.pop().context("unexpected close tag")?;
            }
            Event::Eof => break,
            event => {
                let s = match event {
                    Event::Text(t) => t.decode()?.into_owned(),
                    Event::CData(t) => t.decode()?.into_owned(),
                    Event::GeneralRef(r) => {
                        quick_xml::escape::unescape(&format!("&{};", r.decode()?))?.into_owned()
                    }
                    _ => continue,
                };
                ensure!(!tags.is_empty() || s.trim().is_empty(), "extra feed text");
                if let Some((depth, row)) = &mut entry
                    && let Some(tag) = tags.get(*depth)
                {
                    row.text(tag, &s);
                }
            }
        }
    }
    ensure!(root && tags.is_empty(), "incomplete feed");
    items.sort_by_key(|i| std::cmp::Reverse(i.date));
    Ok(items)
}
