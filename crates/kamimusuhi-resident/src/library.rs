//! Read-only reference libraries (external repositories, datasets) that
//! Kamimusuhi may consult.
//!
//! A library is a directory on the node that holds it (e.g. a git clone on
//! llm_master's HDD). The resident serves it read-only:
//!
//! `POST /v1/library` with a JSON body:
//!
//! * `{"action":"list"}` — libraries on this node and, via peers, elsewhere
//! * `{"action":"tree","library":"<name>","path":"<dir>"}` — one listing
//! * `{"action":"file","library":"<name>","path":"<file>","offset":0,"limit":262144}`
//! * `{"action":"search","library":"<name>","q":"<text>","path":"<dir>","limit":100}`
//! * `{"action":"rag_search","library":"<name>","q":"<text>","path":"<dir>",
//!   "tags":["logistics"],"limit":8,"max_chars":4000,"expand_links":true}`
//! * `{"action":"rag_stats","library":"<name>"}`
//! * `{"action":"json_get","library":"<name>","path":"<file>","pointer":"/a/b"}`
//! * `{"action":"json_find","library":"<name>","path":"<file>","pointer":"/items",
//!   "match":[{"field":"/k","op":"eq|contains","value":"x"}],"mode":"any|all","limit":20}`
//!
//! A request for a library this node does not hold is forwarded to the peer
//! that does, so the Pi can reference data kept on llm_master. Paths are
//! resolved inside the library root only; `.git` is never served.
//!
//! # Incremental index
//!
//! `search` and `rag_search` run against a process-global, per-root index
//! ([`LibraryIndex`]). Every call walks directory entries and compares
//! `(mtime, len)`; only files that changed (or appeared / disappeared) are
//! re-read and re-parsed. A 5,700-note Obsidian vault therefore costs one
//! `stat` per file per query instead of one `read` of the whole vault, and
//! repeated queries touch no file contents at all.
//!
//! The index keeps a lightweight inverted index over normalised ASCII words
//! and CJK bigrams, a `tag -> docs` map and a `wikilink target -> docs` graph,
//! so Japanese vault queries and 1-hop link expansion stay sub-millisecond.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::client::auth;
use crate::config::LibraryConfig;
use crate::state::Shared;

const MAX_SLICE: u64 = 2 * 1024 * 1024;
const DEFAULT_SLICE: u64 = 256 * 1024;
const MAX_HITS: usize = 100;
const MAX_SEARCH_FILE: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;

/// Directories that never enter an index: VCS metadata, build artifacts,
/// virtualenvs, Obsidian's own configuration and the vault trash.
const SKIP_DIRS: [&str; 8] = [
    ".git",
    ".obsidian",
    ".trash",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    ".pytest_cache",
];

/// Notes larger than this are searched from disk but their text is not
/// retained, so one oversized dataset cannot pin memory in a long-lived node.
const MAX_INLINE_FILE: u64 = 8 * 1024 * 1024;

const DEFAULT_RAG_HITS: usize = 8;
const MAX_RAG_HITS: usize = 30;
const DEFAULT_RAG_CHARS: usize = 4_000;
const MAX_RAG_CHARS: usize = 20_000;
const MAX_RAG_TERMS: usize = 24;
const MAX_NEIGHBOURS: usize = 8;
const MAX_LINKS_SHOWN: usize = 12;

/// Resolve `relative` strictly inside `root` (no `..`, no absolute paths,
/// no `.git`, no symlink escape).
fn resolve(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let rel = Path::new(relative.trim_start_matches('/'));
    for component in rel.components() {
        match component {
            Component::Normal(part) if part != ".git" => {}
            Component::CurDir => {}
            _ => return Err("path must stay inside the library".to_owned()),
        }
    }
    let joined = root.join(rel);
    let canonical = joined
        .canonicalize()
        .map_err(|_| "no such path in library".to_owned())?;
    let root = root
        .canonicalize()
        .map_err(|_| "library root is unavailable".to_owned())?;
    if !canonical.starts_with(&root) {
        return Err("path escapes the library".to_owned());
    }
    Ok(canonical)
}

fn tree(lib: &LibraryConfig, path: &str) -> Result<Value, String> {
    let dir = resolve(&lib.path, path)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        entries.push(json!({
            "name": name,
            "type": if meta.is_dir() { "dir" } else { "file" },
            "bytes": meta.is_file().then_some(meta.len()),
        }));
        if entries.len() >= MAX_ENTRIES {
            break;
        }
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({"library": lib.name, "path": path, "entries": entries}))
}

fn file(lib: &LibraryConfig, path: &str, offset: u64, limit: u64) -> Result<Value, String> {
    let target = resolve(&lib.path, path)?;
    let mut handle = fs::File::open(&target).map_err(|e| e.to_string())?;
    let size = handle.metadata().map_err(|e| e.to_string())?.len();
    let limit = limit.clamp(1, MAX_SLICE);
    handle
        .seek(SeekFrom::Start(offset.min(size)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    handle
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let end = offset.min(size) + buf.len() as u64;
    Ok(json!({
        "library": lib.name,
        "path": path,
        "size": size,
        "offset": offset.min(size),
        "next_offset": (end < size).then_some(end),
        "binary": buf.contains(&0),
        "text": String::from_utf8_lossy(&buf),
    }))
}

// ---------------------------------------------------------------------------
// Incremental vault/library index
// ---------------------------------------------------------------------------

/// One heading-scoped slice of a Markdown note. `line_start`/`line_end` are
/// 1-based and inclusive, so the pair indexes the verbatim source.
struct Section {
    heading: String,
    /// ASCII-folded heading, precomputed for scoring.
    heading_key: String,
    level: u8,
    line_start: usize,
    line_end: usize,
}

/// One indexed file. Text files keep their bytes in `content` (unless they
/// are oversized, see [`MAX_INLINE_FILE`]) plus the light metadata the query
/// paths need; binary files keep only their stat fingerprint so that
/// `files_scanned` stays exact without ever re-reading them.
#[derive(Default)]
struct Doc {
    rel: String,
    title: String,
    /// ASCII-folded title, precomputed for scoring.
    title_key: String,
    tags: Vec<String>,
    wikilinks: Vec<String>,
    /// Normalised outgoing wikilink targets (`target`, `dir/target`).
    link_keys: Vec<String>,
    /// Keys this note answers to (`stem`, `dir/stem`), used for reverse links.
    keys: Vec<String>,
    sections: Vec<Section>,
    content: Option<String>,
    deferred: bool,
    readable: bool,
    len: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    tokens: Vec<String>,
    grams: Vec<String>,
    tag_keys: Vec<String>,
}

impl Doc {
    fn is_markdown(&self) -> bool {
        let lower = self.rel.to_ascii_lowercase();
        lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdx")
    }

    fn is_text(&self) -> bool {
        self.content.is_some() || self.deferred
    }
}

#[derive(Default)]
struct Postings {
    /// Lower-cased ASCII words (length >= 2) -> doc ids.
    tokens: HashMap<String, Vec<u32>>,
    /// Lower-cased CJK / alphanumeric character bigrams -> doc ids. Complete
    /// substring prefilter: any occurrence of a needle contains every bigram
    /// of its contiguous runs.
    grams: HashMap<String, Vec<u32>>,
    /// Lower-cased frontmatter/inline tag -> doc ids.
    tags: HashMap<String, Vec<u32>>,
    /// Normalised wikilink target -> doc ids (the link graph).
    links: HashMap<String, Vec<u32>>,
    /// Doc lookup keys (`stem`, `dir/stem`) -> doc ids. Resolves a wikilink
    /// target to the notes it names, the other direction of `links`.
    targets: HashMap<String, Vec<u32>>,
    sections: usize,
}

struct LibraryIndex {
    root: PathBuf,
    docs: Vec<Doc>,
    by_rel: HashMap<String, u32>,
    /// Doc ids sorted by relative path, for deterministic hit ordering.
    order: Vec<u32>,
    postings: Postings,
    files_read: u64,
    refreshes: u64,
    cache_hits: u64,
    queries: u64,
    /// Microseconds spent in the last stat sweep and the last query phase.
    last_refresh_us: u64,
    last_query_us: u64,
}

fn indexes() -> &'static RwLock<HashMap<PathBuf, Arc<RwLock<LibraryIndex>>>> {
    static INDEXES: OnceLock<RwLock<HashMap<PathBuf, Arc<RwLock<LibraryIndex>>>>> = OnceLock::new();
    INDEXES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Run `f` against the live index for `lib`, after an incremental refresh.
/// Each library owns its own lock so indexing one vault never blocks another.
fn with_index<T>(lib: &LibraryConfig, f: impl FnOnce(&mut LibraryIndex) -> T) -> Result<T, String> {
    let root = lib.path.canonicalize().map_err(|e| e.to_string())?;
    let entry = {
        let mut map = indexes()
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        if !root.is_dir() {
            map.remove(&root);
            return Err("library root is unavailable".to_owned());
        }
        Arc::clone(
            map.entry(root.clone())
                .or_insert_with(|| Arc::new(RwLock::new(LibraryIndex::new(root.clone())))),
        )
    };
    let mut index = entry.write().unwrap_or_else(|poison| poison.into_inner());
    index.refresh();
    Ok(f(&mut index))
}

struct ScannedFile {
    rel: String,
    abs: PathBuf,
    mtime_secs: i64,
    mtime_nanos: u32,
    len: u64,
}

fn mtime_parts(meta: &fs::Metadata) -> (i64, u32) {
    let Ok(modified) = meta.modified() else {
        return (0, 0);
    };
    match modified.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => (
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
            elapsed.subsec_nanos(),
        ),
        Err(_) => (0, 0),
    }
}

/// Walk the library once, collecting a stat fingerprint per file. Directory
/// entries are sorted so the resulting doc order is deterministic.
fn walk(root: &Path) -> Vec<ScannedFile> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    // Only symlinked directories can create cycles, so only those need a
    // canonical-path guard.
    let mut seen_symlinks: HashSet<PathBuf> = HashSet::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                    let Ok(canonical) = path.canonicalize() else {
                        continue;
                    };
                    if !seen_symlinks.insert(canonical) {
                        continue;
                    }
                }
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
            // `/` is the wire format on every platform; avoid a second copy on
            // the common Unix path.
            let rel = if relative.contains('\\') {
                relative.replace('\\', "/")
            } else {
                relative.into_owned()
            };
            let (mtime_secs, mtime_nanos) = mtime_parts(&meta);
            files.push(ScannedFile {
                rel,
                abs: path,
                mtime_secs,
                mtime_nanos,
                len: meta.len(),
            });
        }
    }
    files
}

fn drop_posting(map: &mut HashMap<String, Vec<u32>>, key: &str, id: u32) {
    let empty = match map.get_mut(key) {
        Some(list) => {
            list.retain(|&other| other != id);
            list.is_empty()
        }
        None => return,
    };
    if empty {
        map.remove(key);
    }
}

/// Insert keeping the posting list sorted, so intersections can binary-search.
fn add_posting(map: &mut HashMap<String, Vec<u32>>, key: &str, id: u32) {
    let list = map.entry(key.to_owned()).or_default();
    let at = list.partition_point(|&other| other < id);
    if list.get(at) != Some(&id) {
        list.insert(at, id);
    }
}

fn index_doc(postings: &mut Postings, doc: &Doc, id: u32) {
    for token in &doc.tokens {
        add_posting(&mut postings.tokens, token, id);
    }
    for gram in &doc.grams {
        add_posting(&mut postings.grams, gram, id);
    }
    for tag in &doc.tag_keys {
        add_posting(&mut postings.tags, tag, id);
    }
    for key in &doc.link_keys {
        add_posting(&mut postings.links, key, id);
    }
    for key in &doc.keys {
        add_posting(&mut postings.targets, key, id);
    }
    postings.sections = postings.sections.saturating_add(doc.sections.len());
}

fn unindex_doc(postings: &mut Postings, doc: &Doc, id: u32) {
    for token in &doc.tokens {
        drop_posting(&mut postings.tokens, token, id);
    }
    for gram in &doc.grams {
        drop_posting(&mut postings.grams, gram, id);
    }
    for tag in &doc.tag_keys {
        drop_posting(&mut postings.tags, tag, id);
    }
    for key in &doc.link_keys {
        drop_posting(&mut postings.links, key, id);
    }
    for key in &doc.keys {
        drop_posting(&mut postings.targets, key, id);
    }
    postings.sections = postings.sections.saturating_sub(doc.sections.len());
}

fn heading_line(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let level = trimmed.chars().take_while(|ch| *ch == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((u8::try_from(level).unwrap_or(6), text))
}

fn clean_tag(raw: &str) -> String {
    raw.trim()
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '[' | ']' | ',' | '#'))
        .trim()
        .to_lowercase()
}

fn parse_tag_value(rest: &str) -> Vec<String> {
    let rest = rest.trim().trim_start_matches('[').trim_end_matches(']');
    rest.split([',', ' ', '\t'])
        .map(clean_tag)
        .filter(|tag| !tag.is_empty())
        .collect()
}

fn trim_quotes(raw: &str) -> String {
    raw.trim()
        .trim_matches(|ch| matches!(ch, '"' | '\''))
        .trim()
        .to_owned()
}

fn scan_inline_tags(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut tags = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if chars[at] == '#' {
            let boundary = at == 0 || !chars[at - 1].is_alphanumeric();
            if boundary {
                let mut end = at + 1;
                let mut tag = String::new();
                while end < chars.len()
                    && (chars[end].is_alphanumeric() || matches!(chars[end], '_' | '-' | '/'))
                {
                    tag.push(chars[end]);
                    end += 1;
                }
                if tag.chars().any(|ch| ch.is_alphabetic()) {
                    tags.push(tag.to_lowercase());
                }
                at = end;
                continue;
            }
        }
        at += 1;
    }
    tags
}

fn normalize_link(target: &str) -> String {
    let key = target
        .trim()
        .trim_start_matches("./")
        .replace('\\', "/")
        .to_lowercase();
    let key = key.trim_end_matches('/');
    key.strip_suffix(".md").unwrap_or(key).to_owned()
}

fn wikilinks(text: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else { break };
        let inner = &after[..end];
        let target = inner
            .split('|')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .trim();
        if !target.is_empty() && !target.contains('\n') {
            links.push(target.to_owned());
        }
        rest = &after[end + 2..];
    }
    links
}

fn dedup_keep_order(values: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut kept = Vec::with_capacity(values.len());
    for value in values {
        if seen.insert(value.clone()) {
            kept.push(value);
        }
    }
    kept
}

/// Parse YAML frontmatter, headings and wikilinks. Runs on first sight and
/// again only when a file's `(mtime, len)` changes.
fn parse_markdown(doc: &mut Doc, text: &str) {
    let lines: Vec<&str> = text.lines().collect();
    let mut body_start = 0usize;
    let mut front_title: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    if lines.first().is_some_and(|line| line.trim_end() == "---")
        && let Some(end) = lines
            .iter()
            .skip(1)
            .position(|line| matches!(line.trim_end(), "---" | "..."))
    {
        let end = end + 1;
        let mut in_tag_list = false;
        for line in &lines[1..end] {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("tags:") {
                in_tag_list = true;
                tags.extend(parse_tag_value(rest));
            } else if let Some(rest) = trimmed.strip_prefix("tag:") {
                in_tag_list = true;
                tags.extend(parse_tag_value(rest));
            } else if let Some(rest) = trimmed.strip_prefix("title:") {
                front_title = Some(trim_quotes(rest));
            } else if in_tag_list && let Some(item) = trimmed.strip_prefix("- ") {
                tags.push(clean_tag(item));
            } else {
                in_tag_list = false;
            }
        }
        body_start = end + 1;
    }

    let body_start = body_start.min(lines.len());
    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<Section> = None;
    let mut first_heading: Option<String> = None;
    let mut fence = false;
    for (offset, line) in lines[body_start..].iter().enumerate() {
        let lineno = body_start + offset + 1;
        let trimmed = line.trim_start();
        let mut fence_line = false;
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            fence_line = true;
        }
        let heading = if fence || fence_line {
            None
        } else {
            heading_line(line)
        };
        if let Some((level, heading)) = heading {
            if let Some(mut previous) = current.take() {
                previous.line_end = trim_end_line(&lines, previous.line_start, lineno - 1);
                sections.push(previous);
            } else if lineno > body_start + 1
                && lines[body_start..lineno - 1]
                    .iter()
                    .any(|line| !line.trim().is_empty())
            {
                sections.push(Section {
                    heading: String::new(),
                    heading_key: String::new(),
                    level: 0,
                    line_start: body_start + 1,
                    line_end: trim_end_line(&lines, body_start + 1, lineno - 1),
                });
            }
            if level == 1 && first_heading.is_none() {
                first_heading = Some(heading.to_owned());
            }
            current = Some(Section {
                heading: heading.to_owned(),
                heading_key: heading.to_ascii_lowercase(),
                level,
                line_start: lineno,
                line_end: lineno,
            });
            continue;
        }
    }
    if let Some(mut last) = current.take() {
        last.line_end = trim_end_line(&lines, last.line_start, lines.len());
        sections.push(last);
    }

    // Inline `#tags` in note bodies (headings and fenced code excluded).
    let mut in_fence = false;
    for line in &lines[body_start..] {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('#') {
            continue;
        }
        tags.extend(scan_inline_tags(line));
    }
    tags = dedup_keep_order(tags);
    tags.truncate(32);

    let links = dedup_keep_order(wikilinks(text));
    doc.wikilinks = links;
    doc.link_keys = {
        let mut keys: Vec<String> = doc
            .wikilinks
            .iter()
            .map(|target| normalize_link(target))
            .filter(|key| !key.is_empty())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    };
    doc.keys = {
        let stem = doc
            .rel
            .rsplit('/')
            .next()
            .unwrap_or(&doc.rel)
            .rsplit_once('.')
            .map_or_else(
                || doc.rel.rsplit('/').next().unwrap_or(&doc.rel),
                |(head, _)| head,
            );
        let rel_key = doc
            .rel
            .rsplit_once('.')
            .map_or_else(|| doc.rel.clone(), |(head, _)| head.to_owned());
        let mut keys = vec![stem.to_lowercase(), rel_key.to_lowercase()];
        keys.sort();
        keys.dedup();
        keys.retain(|key| !key.is_empty());
        keys
    };
    doc.tag_keys = {
        let mut keys: Vec<String> = tags.iter().map(|tag| clean_tag(tag)).collect();
        keys.sort();
        keys.dedup();
        keys
    };
    doc.tags = tags;
    doc.sections = sections;
    doc.title = front_title
        .filter(|title| !title.is_empty())
        .or(first_heading)
        .unwrap_or_else(|| {
            doc.rel
                .rsplit('/')
                .next()
                .unwrap_or(&doc.rel)
                .rsplit_once('.')
                .map_or_else(|| doc.rel.clone(), |(head, _)| head.to_owned())
        });
    doc.title_key = doc.title.to_ascii_lowercase();
}

/// Last non-blank line in `start..=end`, clamped to `start`.
fn trim_end_line(lines: &[&str], start: usize, end: usize) -> usize {
    let mut last = end.min(lines.len()).max(start);
    while last > start
        && lines
            .get(last - 1)
            .is_none_or(|line| line.trim().is_empty())
    {
        last -= 1;
    }
    last.max(start)
}

fn char_class(ch: char) -> u8 {
    if ch.is_ascii_alphanumeric() {
        1
    } else if is_cjk(ch) {
        2
    } else {
        0
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x3005..=0x3007
            | 0x3040..=0x30ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0xac00..=0xd7af
            | 0xff66..=0xff9f
    )
}

struct Tokenizer {
    words: HashSet<String>,
    grams: HashSet<[char; 2]>,
    word: String,
    previous: Option<char>,
    kind: u8,
}

impl Tokenizer {
    fn new() -> Self {
        Tokenizer {
            words: HashSet::new(),
            grams: HashSet::new(),
            word: String::new(),
            previous: None,
            kind: 0,
        }
    }

    fn flush(&mut self) {
        if self.word.chars().count() >= 2 {
            self.words.insert(std::mem::take(&mut self.word));
        } else {
            self.word.clear();
        }
        self.previous = None;
        self.kind = 0;
    }

    fn feed(&mut self, ch: char, kind: u8) {
        if kind != self.kind {
            self.flush();
        }
        self.kind = kind;
        let ch = ch.to_ascii_lowercase();
        if let Some(previous) = self.previous {
            self.grams.insert([previous, ch]);
        }
        if kind == 1 {
            self.word.push(ch);
        }
        self.previous = Some(ch);
    }

    fn finish(mut self) -> (Vec<String>, Vec<String>) {
        self.flush();
        let mut words: Vec<String> = self.words.into_iter().collect();
        words.sort();
        let mut grams: Vec<String> = self
            .grams
            .into_iter()
            .map(|pair| pair.iter().collect())
            .collect();
        grams.sort();
        (words, grams)
    }
}

fn tokenize(text: &str) -> (Vec<String>, Vec<String>) {
    let mut tokenizer = Tokenizer::new();
    for ch in text.chars() {
        let kind = char_class(ch);
        if kind == 0 {
            tokenizer.flush();
        } else {
            tokenizer.feed(ch, kind);
        }
    }
    tokenizer.finish()
}

fn load_doc(scanned: &ScannedFile) -> Doc {
    let mut doc = Doc {
        rel: scanned.rel.clone(),
        len: scanned.len,
        mtime_secs: scanned.mtime_secs,
        mtime_nanos: scanned.mtime_nanos,
        ..Doc::default()
    };
    if scanned.len > MAX_SEARCH_FILE {
        return doc;
    }
    let Ok(bytes) = fs::read(&scanned.abs) else {
        return doc;
    };
    doc.readable = true;
    if bytes.contains(&0) {
        return doc;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    parse_markdown(&mut doc, &text);
    if scanned.len > MAX_INLINE_FILE {
        doc.deferred = true;
        return doc;
    }
    let (tokens, grams) = tokenize(&text);
    doc.tokens = tokens;
    doc.grams = grams;
    doc.content = Some(text);
    doc
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(64);
    starts.push(0);
    for (offset, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(offset + 1);
        }
    }
    starts
}

fn section_text<'a>(text: &'a str, starts: &[usize], section: &Section) -> &'a str {
    let from = starts
        .get(section.line_start.saturating_sub(1))
        .copied()
        .unwrap_or(text.len());
    let to = starts.get(section.line_end).copied().unwrap_or(text.len());
    &text[from.min(text.len())..to.min(text.len())]
}

fn excerpt_lines(
    text: &str,
    starts: &[usize],
    section: &Section,
    cap: usize,
) -> (String, usize, bool) {
    let mut excerpt = String::new();
    let mut used = 0usize;
    let mut last = section.line_start;
    let mut cut = false;
    let first = section.line_start.saturating_sub(1);
    for line_index in first..section.line_end {
        let Some(&from) = starts.get(line_index) else {
            break;
        };
        let to = starts.get(line_index + 1).copied().unwrap_or(text.len());
        let line = text[from.min(text.len())..to.min(text.len())].trim_end_matches(['\n', '\r']);
        let separator = usize::from(!excerpt.is_empty());
        let width = line.chars().count();
        if used + separator + width > cap {
            let room = cap.saturating_sub(used + separator);
            if room > 0 {
                if separator == 1 {
                    excerpt.push('\n');
                }
                excerpt.extend(line.chars().take(room));
                last = line_index + 1;
            }
            cut = true;
            break;
        }
        if separator == 1 {
            excerpt.push('\n');
        }
        excerpt.push_str(line);
        used += separator + width;
        last = line_index + 1;
    }
    (excerpt, last, cut)
}

impl LibraryIndex {
    fn new(root: PathBuf) -> Self {
        LibraryIndex {
            root,
            docs: Vec::new(),
            by_rel: HashMap::new(),
            order: Vec::new(),
            postings: Postings::default(),
            files_read: 0,
            refreshes: 0,
            cache_hits: 0,
            queries: 0,
            last_refresh_us: 0,
            last_query_us: 0,
        }
    }

    /// Re-stat every entry and re-read only files whose `(mtime, len)`
    /// changed, appeared or disappeared.
    fn refresh(&mut self) {
        let started = std::time::Instant::now();
        self.refreshes = self.refreshes.saturating_add(1);
        let scanned = walk(&self.root);
        if self.docs.is_empty() && !scanned.is_empty() {
            let workers = std::thread::available_parallelism()
                .map_or(4, usize::from)
                .clamp(2, 8);
            let chunk = scanned.len().div_ceil(workers);
            let loaded: Vec<Doc> = std::thread::scope(|scope| {
                let handles: Vec<_> = scanned
                    .chunks(chunk)
                    .map(|slice| {
                        scope.spawn(move || slice.iter().map(load_doc).collect::<Vec<_>>())
                    })
                    .collect();
                let mut all = Vec::with_capacity(scanned.len());
                for handle in handles {
                    if let Ok(part) = handle.join() {
                        all.extend(part);
                    }
                }
                all
            });
            self.files_read = self.files_read.saturating_add(loaded.len() as u64);
            self.docs = loaded;
            self.rebuild();
            self.last_refresh_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            return;
        }
        let mut changed = 0usize;
        for file in &scanned {
            match self.by_rel.get(file.rel.as_str()).copied() {
                Some(id) => {
                    let doc = &self.docs[id as usize];
                    if doc.len == file.len
                        && doc.mtime_secs == file.mtime_secs
                        && doc.mtime_nanos == file.mtime_nanos
                    {
                        continue;
                    }
                    self.reload(id, file);
                }
                None => {
                    let id = u32::try_from(self.docs.len()).unwrap_or(u32::MAX);
                    self.docs.push(Doc {
                        rel: file.rel.clone(),
                        len: file.len,
                        mtime_secs: file.mtime_secs,
                        mtime_nanos: file.mtime_nanos,
                        ..Doc::default()
                    });
                    self.by_rel.insert(file.rel.clone(), id);
                    self.reload(id, file);
                    self.insert_order(id);
                }
            }
            changed += 1;
        }
        if self.docs.len() != scanned.len() {
            let present: HashSet<&str> = scanned.iter().map(|file| file.rel.as_str()).collect();
            let mut kept = Vec::with_capacity(scanned.len());
            for doc in std::mem::take(&mut self.docs) {
                if present.contains(doc.rel.as_str()) {
                    kept.push(doc);
                }
            }
            self.docs = kept;
            self.rebuild();
            changed += 1;
        }
        if changed == 0 {
            self.cache_hits = self.cache_hits.saturating_add(1);
        }
        self.last_refresh_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    }

    fn reload(&mut self, id: u32, file: &ScannedFile) {
        let old = std::mem::take(&mut self.docs[id as usize]);
        let new = load_doc(file);
        let vocabulary_changed = old.tokens != new.tokens
            || old.grams != new.grams
            || old.tag_keys != new.tag_keys
            || old.link_keys != new.link_keys
            || old.sections.len() != new.sections.len();
        if vocabulary_changed {
            unindex_doc(&mut self.postings, &old, id);
            index_doc(&mut self.postings, &new, id);
        }
        self.files_read = self.files_read.saturating_add(1);
        self.docs[id as usize] = new;
    }

    fn insert_order(&mut self, id: u32) {
        let rel = self.docs[id as usize].rel.clone();
        let docs = &self.docs;
        let at = self
            .order
            .partition_point(|&other| docs[other as usize].rel < rel);
        self.order.insert(at, id);
    }

    fn rebuild(&mut self) {
        self.postings = Postings::default();
        self.by_rel.clear();
        for (position, doc) in self.docs.iter().enumerate() {
            let id = position as u32;
            self.by_rel.insert(doc.rel.clone(), id);
            index_doc(&mut self.postings, doc, id);
        }
        self.order.clear();
        self.order.extend(0..self.docs.len() as u32);
        let docs = &self.docs;
        self.order
            .sort_by(|a, b| docs[*a as usize].rel.cmp(&docs[*b as usize].rel));
    }

    fn text_docs(&self) -> usize {
        self.docs.iter().filter(|doc| doc.is_text()).count()
    }

    /// Full text for a doc: in memory, or a one-off disk read for the rare
    /// oversized file.
    fn text_of<'a>(&'a self, doc: &'a Doc) -> Option<Cow<'a, str>> {
        if let Some(text) = &doc.content {
            return Some(Cow::Borrowed(text));
        }
        if doc.deferred {
            let bytes = fs::read(self.root.join(&doc.rel)).ok()?;
            return Some(Cow::Owned(String::from_utf8_lossy(&bytes).into_owned()));
        }
        None
    }

    fn outgoing(&self, doc: &Doc) -> Vec<u32> {
        let mut ids = Vec::new();
        for key in &doc.link_keys {
            if let Some(list) = self.postings.targets.get(key) {
                ids.extend_from_slice(list);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn incoming(&self, id: u32, doc: &Doc) -> Vec<u32> {
        let mut ids = Vec::new();
        for key in &doc.keys {
            if let Some(list) = self.postings.links.get(key) {
                ids.extend_from_slice(list);
            }
        }
        ids.retain(|&other| other != id);
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Candidate docs for a needle: intersect the bigram posting lists of the
    /// needle's contiguous runs. `None` means "no safe prefilter", i.e. scan
    /// everything (punctuation-only or single-character runs).
    fn candidate_ids(&self, needle: &str) -> Option<Vec<u32>> {
        let keys = query_bigrams(needle)?;
        let mut lists: Vec<&[u32]> = Vec::with_capacity(keys.len());
        for key in &keys {
            match self.postings.grams.get(key) {
                Some(list) => lists.push(list.as_slice()),
                None => return Some(Vec::new()),
            }
        }
        let at = lists
            .iter()
            .enumerate()
            .min_by_key(|(_, list)| list.len())
            .map(|(at, _)| at)?;
        let mut ids = lists[at].to_vec();
        for (position, list) in lists.iter().enumerate() {
            if position == at {
                continue;
            }
            ids.retain(|id| list.binary_search(id).is_ok());
            if ids.is_empty() {
                break;
            }
        }
        Some(ids)
    }

    fn document_frequency(&self, term: &str) -> usize {
        if let Some(list) = self.postings.tokens.get(term) {
            return list.len();
        }
        let chars: Vec<char> = term.chars().collect();
        let mut rarest = 0usize;
        for pair in chars.windows(2) {
            let key: String = pair.iter().collect();
            if let Some(list) = self.postings.grams.get(&key) {
                rarest = if rarest == 0 {
                    list.len()
                } else {
                    rarest.min(list.len())
                };
            }
        }
        rarest
    }
}

/// Every adjacent bigram inside the contiguous ASCII-alphanumeric and CJK
/// runs of a needle. A document containing the needle must contain all of
/// them, so their intersection is a complete (never lossy) prefilter.
fn query_bigrams(needle: &str) -> Option<Vec<String>> {
    let mut keys: Vec<String> = Vec::new();
    let mut run: Vec<char> = Vec::new();
    let mut kind = 0u8;
    for ch in needle.chars() {
        let next = char_class(ch);
        if next == kind && next != 0 {
            run.push(ch);
            continue;
        }
        if !push_run_bigrams(&mut run, &mut keys) {
            return None;
        }
        kind = next;
        if next != 0 {
            run.push(ch);
        }
    }
    if !push_run_bigrams(&mut run, &mut keys) {
        return None;
    }
    keys.sort();
    keys.dedup();
    if keys.is_empty() { None } else { Some(keys) }
}

/// Append a run's bigrams; returns false when the run is too short to be
/// prefiltered (a single-character run can appear inside a longer token).
fn push_run_bigrams(run: &mut Vec<char>, keys: &mut Vec<String>) -> bool {
    let usable = match run.len() {
        0 => true,
        1 => false,
        _ => {
            for pair in run.windows(2) {
                keys.push(pair.iter().map(|ch| ch.to_ascii_lowercase()).collect());
            }
            true
        }
    };
    run.clear();
    usable
}

/// Query terms for RAG scoring: lower-cased ASCII words plus CJK runs (with
/// bigrams for long runs).
fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut cjk = String::new();
    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() {
            if !cjk.is_empty() {
                flush_cjk(&mut cjk, &mut terms);
            }
            word.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_word(&mut word, &mut terms);
            cjk.push(ch);
        } else {
            flush_word(&mut word, &mut terms);
            flush_cjk(&mut cjk, &mut terms);
        }
    }
    flush_word(&mut word, &mut terms);
    flush_cjk(&mut cjk, &mut terms);
    terms.sort();
    terms.dedup();
    terms.truncate(MAX_RAG_TERMS);
    terms
}

fn flush_word(word: &mut String, terms: &mut Vec<String>) {
    if word.chars().count() >= 2 {
        terms.push(std::mem::take(word));
    } else {
        word.clear();
    }
}

fn flush_cjk(run: &mut String, terms: &mut Vec<String>) {
    let chars: Vec<char> = run.chars().collect();
    if chars.len() <= 4 {
        if chars.len() >= 2 {
            terms.push(run.clone());
        }
    } else {
        // Long Japanese runs become non-overlapping bigrams: phrase matches
        // still hit every term, while partial matches score proportionally.
        for pair in chars.chunks(2).filter(|pair| pair.len() == 2) {
            terms.push(pair.iter().collect());
        }
    }
    run.clear();
}

/// Copy `text` with ASCII letters lower-cased. Unlike `str::to_lowercase`
/// this preserves the byte length, so section line offsets computed on the
/// original text slice the folded copy directly.
fn fold_ascii(text: &str) -> String {
    text.to_ascii_lowercase()
}

fn count_matches(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut rest = haystack;
    while let Some(at) = rest.find(needle) {
        count += 1;
        rest = &rest[at + needle.len()..];
    }
    count
}

struct TermStat {
    term: String,
    /// Lower-cased bigrams of the term: a cheap, complete "could this note
    /// contain it" test against `Doc::grams`.
    keys: Vec<String>,
    idf: f64,
}

fn term_stats(index: &LibraryIndex, terms: &[String]) -> Vec<TermStat> {
    let total = index.text_docs() as f64;
    terms
        .iter()
        .map(|term| {
            let df = index.document_frequency(term) as f64;
            let idf = (1.0 + (total - df + 0.5) / (df + 0.5)).ln().max(0.05);
            let chars: Vec<char> = term.chars().collect();
            let keys = chars.windows(2).map(|pair| pair.iter().collect()).collect();
            TermStat {
                term: term.clone(),
                keys,
                idf,
            }
        })
        .collect()
}

/// Necessary (never lossy) containment test: every bigram of the term must be
/// indexed for the note.
fn term_in_doc(doc: &Doc, stat: &TermStat) -> bool {
    !stat.keys.is_empty()
        && stat
            .keys
            .iter()
            .all(|key| doc.grams.binary_search(key).is_ok())
}

/// BM25-flavoured section score with heading/title/tag boosts and link
/// centrality. `body`, `heading` and `title` must already be ASCII-folded.
/// Returns 0 when the section matches no query term.
fn score_section(
    body: &str,
    heading: &str,
    title: &str,
    tags: &[String],
    stats: &[TermStat],
    centrality: f64,
) -> f64 {
    if stats.is_empty() {
        return 0.0;
    }
    let mut score = 0.0;
    let mut matched = 0usize;
    for stat in stats {
        let frequency = count_matches(body, &stat.term);
        if frequency == 0 {
            continue;
        }
        matched += 1;
        let frequency = frequency as f64;
        score += stat.idf * (frequency * 2.2) / (frequency + 1.2);
    }
    if matched == 0 {
        return 0.0;
    }
    let term_count = stats.len() as f64;
    let coverage = matched as f64 / term_count;
    score *= 0.35 + 0.65 * coverage;
    let heading_hits = stats
        .iter()
        .filter(|stat| heading.contains(&stat.term))
        .count() as f64;
    let title_hits = stats
        .iter()
        .filter(|stat| title.contains(&stat.term))
        .count() as f64;
    score *= 1.0 + 0.6 * (heading_hits / term_count);
    score *= 1.0 + 0.3 * (title_hits / term_count);
    if tags.iter().any(|tag| {
        stats
            .iter()
            .any(|stat| tag.contains(&stat.term) || stat.term.contains(tag.as_str()))
    }) {
        score *= 1.15;
    }
    score * (1.0 + 0.15 * centrality.min(4.0))
}

fn round_score(score: f64) -> f64 {
    (score * 10_000.0).round() / 10_000.0
}

fn tags_pass(doc: &Doc, wanted: &[String]) -> bool {
    wanted.is_empty()
        || doc.tag_keys.iter().any(|tag| {
            wanted
                .iter()
                .any(|want| tag == want || tag.starts_with(&format!("{want}/")))
        })
}

fn display_tags(excerpt: &str, doc: &Doc) -> Vec<String> {
    let mut tags = doc.tags.clone();
    for tag in scan_inline_tags(excerpt) {
        if !tags.iter().any(|kept| kept.eq_ignore_ascii_case(&tag)) {
            tags.push(tag);
        }
    }
    tags.truncate(MAX_LINKS_SHOWN);
    tags
}

enum Scope {
    All,
    Prefix(String),
    Exact(String),
}

impl Scope {
    fn matches(&self, rel: &str) -> bool {
        match self {
            Scope::All => true,
            Scope::Exact(exact) => rel == exact,
            Scope::Prefix(prefix) => {
                rel == prefix
                    || (rel.starts_with(prefix.as_str())
                        && rel.as_bytes().get(prefix.len()) == Some(&b'/'))
            }
        }
    }
}

fn scope_of(root: &Path, sub: &str) -> Result<Scope, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let target = resolve(&root, sub)?;
    let rel = target
        .strip_prefix(&root)
        .map_err(|_| "path escapes the library".to_owned())?
        .to_string_lossy()
        .replace('\\', "/");
    Ok(if rel.is_empty() {
        Scope::All
    } else if target.is_dir() {
        Scope::Prefix(rel)
    } else {
        Scope::Exact(rel)
    })
}

fn search(lib: &LibraryConfig, needle: &str, path: &str, limit: u64) -> Result<Value, String> {
    if needle.chars().count() < 2 {
        return Err("q must be at least 2 characters".to_owned());
    }
    let limit = usize::try_from(limit.clamp(1, MAX_HITS as u64)).unwrap_or(MAX_HITS);
    let scope = scope_of(&lib.path, path)?;
    with_index(lib, |index| {
        let started = std::time::Instant::now();
        let candidates = index.candidate_ids(needle);
        let mut hits = Vec::new();
        let mut scanned = 0u64;
        let mut truncated = false;
        'search: for &id in &index.order {
            let doc = &index.docs[id as usize];
            if !scope.matches(&doc.rel) || !doc.readable || doc.len > MAX_SEARCH_FILE {
                continue;
            }
            scanned += 1;
            if let Some(list) = &candidates
                && !list.contains(&id)
                && !doc.deferred
            {
                continue;
            }
            let Some(text) = index.text_of(doc) else {
                continue;
            };
            // Every occurrence, not just the first per line: data files are
            // often a single minified line.
            for (lineno, line) in text.lines().enumerate() {
                for (pos, _) in line.match_indices(needle) {
                    // Only report truncation when a real additional hit exists.
                    if hits.len() == limit {
                        truncated = true;
                        break 'search;
                    }
                    let from = line[..pos]
                        .char_indices()
                        .rev()
                        .nth(80)
                        .map_or(0, |(index, _)| index);
                    let snippet: String = line[from..].chars().take(240).collect();
                    hits.push(
                        json!({"path": doc.rel, "line": lineno + 1, "byte": pos, "snippet": snippet}),
                    );
                }
            }
        }
        let value = json!({"library": lib.name, "q": needle, "files_scanned": scanned,
               "truncated": truncated, "hits": hits});
        index.last_query_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        value
    })
}

struct Scored {
    doc: u32,
    section: usize,
    score: f64,
}

fn rag_search(lib: &LibraryConfig, request: &Value) -> Result<Value, String> {
    let query = request["q"].as_str().unwrap_or("").trim().to_owned();
    if query.is_empty() {
        return Err("q must not be empty".to_owned());
    }
    let terms = query_terms(&query);
    let limit = request["limit"]
        .as_u64()
        .map_or(DEFAULT_RAG_HITS, |value| {
            usize::try_from(value).unwrap_or(MAX_RAG_HITS)
        })
        .clamp(1, MAX_RAG_HITS);
    let max_chars = request["max_chars"]
        .as_u64()
        .map_or(DEFAULT_RAG_CHARS, |value| {
            usize::try_from(value).unwrap_or(MAX_RAG_CHARS)
        })
        .clamp(120, MAX_RAG_CHARS);
    let expand_links = request["expand_links"].as_bool().unwrap_or(true);
    let wanted_tags: Vec<String> = match &request["tags"] {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(clean_tag)
            .filter(|tag| !tag.is_empty())
            .collect(),
        Value::String(tag) => vec![clean_tag(tag)],
        _ => Vec::new(),
    };
    let scope = scope_of(&lib.path, request["path"].as_str().unwrap_or(""))?;

    with_index(lib, |index| {
        let started = std::time::Instant::now();
        index.queries = index.queries.saturating_add(1);
        let stats = term_stats(index, &terms);
        let candidates = index.candidate_ids(&query);

        // Stage 1: rank notes cheaply (indexed bigrams + heading hits), so a
        // query that matches most of a large vault does not pay full section
        // scoring for every note. Oversized on-disk notes bypass the ranking
        // because they are not tokenised.
        let mut shortlist: Vec<(f64, u32)> = Vec::new();
        let mut deferred: Vec<u32> = Vec::new();
        let term_count = stats.len().max(1) as f64;
        for &id in &index.order {
            let doc = &index.docs[id as usize];
            if !scope.matches(&doc.rel)
                || !doc.readable
                || !doc.is_markdown()
                || doc.sections.is_empty()
                || !tags_pass(doc, &wanted_tags)
            {
                continue;
            }
            if doc.deferred {
                deferred.push(id);
                continue;
            }
            if let Some(list) = &candidates
                && !list.contains(&id)
            {
                continue;
            }
            let mut matched = 0usize;
            let mut prescore = 0.0;
            for stat in &stats {
                if term_in_doc(doc, stat) {
                    matched += 1;
                    prescore += stat.idf;
                }
            }
            if matched == 0 {
                continue;
            }
            prescore *= 0.35 + 0.65 * matched as f64 / term_count;
            let heading_hits = doc
                .sections
                .iter()
                .filter(|section| {
                    stats
                        .iter()
                        .any(|stat| section.heading_key.contains(&stat.term))
                })
                .count() as f64;
            let title_hits = stats
                .iter()
                .filter(|stat| doc.title_key.contains(&stat.term))
                .count() as f64;
            prescore *= 1.0 + 0.25 * (heading_hits / term_count).min(1.0);
            prescore *= 1.0 + 0.15 * (title_hits / term_count);
            shortlist.push((prescore, id));
        }
        shortlist.sort_by(|a, b| b.0.total_cmp(&a.0));
        shortlist.truncate((limit * 6).max(48));
        let mut selected: Vec<u32> = shortlist.into_iter().map(|(_, id)| id).collect();
        for id in deferred {
            if !selected.contains(&id) {
                selected.push(id);
            }
        }

        // Stage 2: exact BM25-flavoured section scoring on the shortlist.
        let mut scored: Vec<Scored> = Vec::new();
        for id in selected {
            let doc = &index.docs[id as usize];
            let Some(text) = index.text_of(doc) else {
                continue;
            };
            // ASCII-only folding keeps byte offsets stable, so one copy per
            // candidate serves every section without per-section allocation.
            let folded = fold_ascii(&text);
            let starts = line_starts(&folded);
            let centrality = index.incoming(id, doc).len() as f64;
            for (position, section) in doc.sections.iter().enumerate() {
                let body = section_text(&folded, &starts, section);
                let score = score_section(
                    body,
                    &section.heading_key,
                    &doc.title_key,
                    &doc.tag_keys,
                    &stats,
                    centrality,
                );
                if score > 0.0 {
                    scored.push(Scored {
                        doc: id,
                        section: position,
                        score,
                    });
                }
            }
        }

        // 1-hop [[wikilink]] expansion: neighbours of the best matches are
        // pulled in (and boosted), so connected notes surface even when the
        // query words live only in the linking note.
        let mut linked_via: HashMap<u32, Vec<String>> = HashMap::new();
        if expand_links && !scored.is_empty() {
            scored.sort_by(|a, b| b.score.total_cmp(&a.score));
            let mut seeds: Vec<u32> = Vec::new();
            let mut best: HashMap<u32, f64> = HashMap::new();
            for item in &scored {
                if best.contains_key(&item.doc) {
                    continue;
                }
                best.insert(item.doc, item.score);
                seeds.push(item.doc);
                if seeds.len() >= MAX_NEIGHBOURS {
                    break;
                }
            }
            let mut known: HashSet<u32> = scored.iter().map(|item| item.doc).collect();
            let mut extra: Vec<Scored> = Vec::new();
            for parent in seeds {
                let parent_doc = &index.docs[parent as usize];
                let parent_score = best.get(&parent).copied().unwrap_or(0.0);
                let mut neighbours = index.outgoing(parent_doc);
                neighbours.extend(index.incoming(parent, parent_doc));
                neighbours.sort_unstable();
                neighbours.dedup();
                for neighbour in neighbours {
                    if neighbour == parent || known.contains(&neighbour) {
                        continue;
                    }
                    let doc = &index.docs[neighbour as usize];
                    if !scope.matches(&doc.rel)
                        || !doc.readable
                        || !doc.is_markdown()
                        || doc.sections.is_empty()
                        || !tags_pass(doc, &wanted_tags)
                    {
                        continue;
                    }
                    let Some(text) = index.text_of(doc) else {
                        continue;
                    };
                    let folded = fold_ascii(&text);
                    let starts = line_starts(&folded);
                    let back_links: Vec<String> = parent_doc
                        .keys
                        .iter()
                        .map(|key| format!("[[{key}]]"))
                        .chain(std::iter::once(format!("[[{}]]", parent_doc.title_key)))
                        .collect();
                    let mut pick: Option<(usize, f64)> = None;
                    for (position, section) in doc.sections.iter().enumerate() {
                        let body = section_text(&folded, &starts, section);
                        let links_back = back_links.iter().any(|link| body.contains(link));
                        let score = score_section(
                            body,
                            &section.heading_key,
                            &doc.title_key,
                            &doc.tag_keys,
                            &stats,
                            0.0,
                        );
                        let score = if score > 0.0 {
                            score
                        } else if links_back {
                            parent_score * 0.5
                        } else {
                            0.0
                        };
                        if score > 0.0 && pick.is_none_or(|(_, best_score)| score > best_score) {
                            pick = Some((position, score));
                        }
                    }
                    let Some((position, score)) = pick else {
                        continue;
                    };
                    known.insert(neighbour);
                    extra.push(Scored {
                        doc: neighbour,
                        section: position,
                        score: score * 1.25,
                    });
                    linked_via
                        .entry(neighbour)
                        .or_default()
                        .push(parent_doc.rel.clone());
                }
            }
            scored.extend(extra);
        }

        let docs = &index.docs;
        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| docs[a.doc as usize].rel.cmp(&docs[b.doc as usize].rel))
                .then_with(|| {
                    docs[a.doc as usize].sections[a.section]
                        .line_start
                        .cmp(&docs[b.doc as usize].sections[b.section].line_start)
                })
        });

        // Pack verbatim excerpts into the caller's token budget. Each excerpt
        // gets at most a third of the budget so many notes fit.
        let per_excerpt = (max_chars / 3).max(600).min(max_chars);
        let total = scored.len();
        let mut results: Vec<Value> = Vec::new();
        let mut used = 0usize;
        let mut truncated = false;
        let mut per_doc: HashMap<u32, usize> = HashMap::new();
        for (position, item) in scored.iter().enumerate() {
            if results.len() >= limit {
                truncated = true;
                break;
            }
            // At most two sections per note: enough local context without
            // spending the token budget on one long file.
            let seen = per_doc.entry(item.doc).or_default();
            if *seen >= 2 {
                continue;
            }
            let doc = &index.docs[item.doc as usize];
            let section = &doc.sections[item.section];
            let remaining = max_chars.saturating_sub(used);
            if remaining < 120 {
                truncated = true;
                break;
            }
            let Some(text) = index.text_of(doc) else {
                continue;
            };
            let starts = line_starts(&text);
            let (excerpt, last_line, cut) =
                excerpt_lines(&text, &starts, section, per_excerpt.min(remaining));
            if excerpt.trim().is_empty() {
                continue;
            }
            used += excerpt.chars().count();
            *seen += 1;
            truncated |= cut || position + 1 < total;
            let mut linked_from: Vec<String> = match linked_via.get(&item.doc) {
                Some(list) => list.clone(),
                None => index
                    .incoming(item.doc, doc)
                    .iter()
                    .map(|&other| index.docs[other as usize].rel.clone())
                    .collect(),
            };
            linked_from.sort();
            linked_from.dedup();
            linked_from.truncate(5);
            let wikilinks: Vec<String> = doc
                .wikilinks
                .iter()
                .take(MAX_LINKS_SHOWN)
                .cloned()
                .collect();
            results.push(json!({
                "path": doc.rel,
                "heading": section.heading,
                "level": section.level,
                "line_start": section.line_start,
                "line_end": last_line,
                "score": round_score(item.score),
                "tags": display_tags(&excerpt, doc),
                "wikilinks": wikilinks,
                "linked_from": linked_from,
                "excerpt": excerpt,
            }));
        }

        let value = json!({
            "library": lib.name,
            "q": query,
            "returned": results.len(),
            "truncated": truncated,
            "limit": limit,
            "max_chars": max_chars,
            "excerpt_chars": used,
            "indexed_files": index.text_docs(),
            "results": results,
        });
        index.last_query_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        value
    })
}

fn rag_stats(lib: &LibraryConfig) -> Result<Value, String> {
    with_index(lib, |index| {
        let wikilink_edges: usize = index.postings.links.values().map(Vec::len).sum();
        json!({
            "library": lib.name,
            "indexed_files": index.text_docs(),
            "scanned_files": index
                .docs
                .iter()
                .filter(|doc| doc.readable && doc.len <= MAX_SEARCH_FILE)
                .count(),
            "total_sections": index.postings.sections,
            "unique_tokens": index.postings.tokens.len(),
            "unique_grams": index.postings.grams.len(),
            "wikilink_edges": wikilink_edges,
            "cache_hits": index.cache_hits,
            "files_read": index.files_read,
            "refreshes": index.refreshes,
            "queries": index.queries,
            "last_refresh_us": index.last_refresh_us,
            "last_query_us": index.last_query_us,
        })
    })
}

const MAX_JSON_FILE: u64 = 128 * 1024 * 1024;
const DEFAULT_JSON_BYTES: usize = 20_000;
const MAX_JSON_BYTES: usize = 200_000;

fn load_json(lib: &LibraryConfig, path: &str) -> Result<Value, String> {
    let target = resolve(&lib.path, path)?;
    let size = fs::metadata(&target).map_err(|e| e.to_string())?.len();
    if size > MAX_JSON_FILE {
        return Err(format!("{path} is too large for JSON tools ({size} bytes)"));
    }
    let bytes = fs::read(&target).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{path} is not JSON: {e}"))
}

/// Shrink a value to at most `max` serialized bytes, keeping its shape.
fn bounded(value: &Value, max: usize) -> (Value, bool) {
    let text = value.to_string();
    if text.len() <= max {
        return (value.clone(), false);
    }
    let summary = match value {
        Value::Object(map) => json!({
            "type": "object",
            "key_count": map.len(),
            "keys": map.keys().take(200).collect::<Vec<_>>(),
        }),
        Value::Array(items) => {
            let mut head = Vec::new();
            let mut used = 0;
            for item in items {
                used += item.to_string().len();
                if used > max / 2 {
                    break;
                }
                head.push(item.clone());
            }
            json!({"type": "array", "length": items.len(), "head": head})
        }
        Value::String(s) => Value::String(s.chars().take(max / 4).collect()),
        other => other.clone(),
    };
    (summary, true)
}

fn json_get(lib: &LibraryConfig, path: &str, pointer: &str, max: usize) -> Result<Value, String> {
    let doc = load_json(lib, path)?;
    let value = doc
        .pointer(pointer)
        .ok_or_else(|| format!("no value at {pointer:?} in {path}"))?;
    let (value, truncated) = bounded(value, max.clamp(1000, MAX_JSON_BYTES));
    Ok(
        json!({"library": lib.name, "path": path, "pointer": pointer,
              "truncated": truncated, "value": value}),
    )
}

/// One condition: `field` is a JSON pointer inside each element (`_key` is
/// the element's key when the collection is an object).
fn matches(key: Option<&str>, item: &Value, cond: &Value) -> bool {
    let field = cond["field"].as_str().unwrap_or("");
    let want = match &cond["value"] {
        Value::String(s) => s.clone(),
        Value::Null => return false,
        other => other.to_string(),
    };
    let got = if field == "_key" {
        key.map(str::to_owned)
    } else {
        item.pointer(field).map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    let Some(got) = got else { return false };
    match cond["op"].as_str().unwrap_or("eq") {
        "contains" => got.contains(&want),
        _ => got == want,
    }
}

fn json_find(lib: &LibraryConfig, request: &Value) -> Result<Value, String> {
    let path = request["path"].as_str().unwrap_or("");
    let pointer = request["pointer"].as_str().unwrap_or("");
    let conditions = request["match"]
        .as_array()
        .filter(|c| !c.is_empty())
        .ok_or("match must be a non-empty array of {field, op, value}")?;
    let all = request["mode"].as_str() == Some("all");
    let limit = usize::try_from(request["limit"].as_u64().unwrap_or(20))
        .unwrap_or(20)
        .clamp(1, 200);
    let doc = load_json(lib, path)?;
    let collection = doc
        .pointer(pointer)
        .ok_or_else(|| format!("no collection at {pointer:?} in {path}"))?;
    let elements: Vec<(Option<&str>, &Value)> = match collection {
        Value::Array(items) => items.iter().map(|v| (None, v)).collect(),
        Value::Object(map) => map.iter().map(|(k, v)| (Some(k.as_str()), v)).collect(),
        _ => return Err("pointer must name an array or object".to_owned()),
    };
    let mut found = Vec::new();
    let mut total = 0usize;
    for (key, item) in elements {
        let hit = if all {
            conditions.iter().all(|c| matches(key, item, c))
        } else {
            conditions.iter().any(|c| matches(key, item, c))
        };
        if hit {
            total += 1;
            if found.len() < limit {
                let (value, _) = bounded(item, 8000);
                found.push(match key {
                    Some(k) => json!({"_key": k, "value": value}),
                    None => value,
                });
            }
        }
    }
    Ok(
        json!({"library": lib.name, "path": path, "pointer": pointer,
              "total_matches": total, "returned": found.len(), "items": found}),
    )
}

fn describe(lib: &LibraryConfig, node: &str) -> Value {
    json!({
        "name": lib.name,
        "node": node,
        "description": lib.description,
        "source": lib.source,
        "available": lib.path.is_dir(),
    })
}

/// Listing a peer's libraries is catalog metadata; a stalled peer must not
/// hold it open past the caller's own deadline.
const PEER_LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// A forwarded read/search is real work; keep the original allowance.
const PEER_CALL_TIMEOUT: Duration = Duration::from_secs(60);

fn post(
    url: &str,
    body: &Value,
    token: Option<&str>,
    timeout: Duration,
) -> Result<(u16, Value), String> {
    use kamimusuhi_resource_http::{Endpoint, TrustAnchors, http};
    let endpoint = Endpoint::parse(url, "/v1/library")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        timeout,
        &TrustAnchors::Webpki,
    )
    .map_err(|e| crate::probes::describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    Ok((response.status, value))
}

/// Handle `POST /v1/library`.
pub fn handle(shared: &Shared, request: &Value) -> (u16, Value) {
    let local = &shared.config.libraries;
    let node = &shared.config.node.id;
    let token = shared.token.as_deref();
    // A forwarded request is answered from this node only (one hop).
    let local_only = request["local_only"].as_bool().unwrap_or(false);
    let action = request["action"].as_str().unwrap_or("list");
    let text = |key: &str| request[key].as_str().unwrap_or("").to_owned();

    if action == "list" {
        let mut all: Vec<Value> = local.iter().map(|l| describe(l, node)).collect();
        if !local_only {
            let ask = json!({"action": "list", "local_only": true});
            for peer in &shared.config.peers {
                if !shared.peer_healthy(&peer.id) {
                    continue;
                }
                if let Ok((200, v)) = post(&shared.peer_url(peer), &ask, token, PEER_LIST_TIMEOUT)
                    && let Some(list) = v["libraries"].as_array()
                {
                    all.extend(list.iter().cloned());
                }
            }
        }
        return (200, json!({"libraries": all}));
    }

    let name = text("library");
    let Some(lib) = local.iter().find(|l| l.name == name) else {
        if !local_only {
            let mut forwarded = request.clone();
            forwarded["local_only"] = Value::Bool(true);
            for peer in &shared.config.peers {
                if !shared.peer_healthy(&peer.id) {
                    continue;
                }
                // The holder's answer (including its errors) is the answer.
                if let Ok((status, v)) =
                    post(&shared.peer_url(peer), &forwarded, token, PEER_CALL_TIMEOUT)
                    && status != 404
                {
                    return (status, v);
                }
            }
        }
        return (404, json!({"error": format!("library {name:?} not found")}));
    };
    let sub = text("path");
    let result = match action {
        "tree" => tree(lib, &sub),
        "file" => file(
            lib,
            &sub,
            request["offset"].as_u64().unwrap_or(0),
            request["limit"].as_u64().unwrap_or(DEFAULT_SLICE),
        ),
        "search" => search(
            lib,
            &text("q"),
            &sub,
            request["limit"].as_u64().unwrap_or(MAX_HITS as u64),
        ),
        "rag_search" => rag_search(lib, request),
        "rag_stats" => rag_stats(lib),
        "json_get" => json_get(
            lib,
            &sub,
            &text("pointer"),
            usize::try_from(request["max_bytes"].as_u64().unwrap_or(0))
                .ok()
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_JSON_BYTES),
        ),
        "json_find" => json_find(lib, request),
        _ => Err(
            "action must be list, tree, file, search, rag_search, rag_stats, json_get or json_find"
                .to_owned(),
        ),
    };
    match result {
        Ok(v) => (200, v),
        Err(e) => (400, json!({"error": e})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(dir: &Path) -> LibraryConfig {
        LibraryConfig {
            name: "demo".to_owned(),
            path: dir.to_path_buf(),
            description: None,
            source: None,
        }
    }

    #[test]
    fn serves_inside_root_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
        fs::create_dir_all(dir.path().join(".git")).expect("mkdir");
        fs::write(dir.path().join("sub/a.txt"), "トヨタ自動車 7203\nother\n").expect("write");
        let l = lib(dir.path());

        let t = tree(&l, "").expect("tree");
        let names: Vec<&str> = t["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert_eq!(names, ["sub"], ".git hidden");

        let f = file(&l, "sub/a.txt", 0, 10).expect("file");
        assert_eq!(f["size"], "トヨタ自動車 7203\nother\n".len());
        assert_eq!(f["next_offset"], 10);

        let s = search(&l, "7203", "", MAX_HITS as u64).expect("search");
        assert_eq!(s["hits"][0]["path"], "sub/a.txt");
        assert_eq!(s["hits"][0]["line"], 1);

        assert!(file(&l, "../etc/passwd", 0, 10).is_err());
        assert!(
            file(&l, "/etc/passwd", 0, 10).is_err(),
            "absolute is re-rooted, then missing"
        );
        assert!(tree(&l, ".git").is_err());
    }

    #[test]
    fn search_marks_truncated_only_when_more_hits_exist() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("data.json");
        let l = lib(dir.path());

        // Multiple matches on one minified line must each count toward the cap.
        fs::write(&path, r#"["トヨタ", "トヨタ"]"#).expect("write");
        for limit in [2, 8] {
            let found = search(&l, "トヨタ", "", limit).expect("search");
            assert_eq!(found["hits"].as_array().expect("hits").len(), 2);
            assert_eq!(found["truncated"], false);
            assert_eq!(found["hits"][0]["path"], "data.json");
            assert_eq!(found["hits"][0]["line"], 1);
            assert!(
                found["hits"][0]["snippet"]
                    .as_str()
                    .expect("snippet")
                    .contains("トヨタ")
            );
            let decoded: Value = serde_json::from_str(&found.to_string()).expect("valid JSON");
            assert_eq!(decoded, found);
        }

        let found = search(&l, "トヨタ", "", 1).expect("search");
        assert_eq!(found["hits"].as_array().expect("hits").len(), 1);
        assert_eq!(found["truncated"], true);

        // An additional match in a different directory also signals truncation.
        fs::create_dir(dir.path().join("sub")).expect("mkdir");
        fs::write(dir.path().join("sub/more.txt"), "トヨタ").expect("write");
        let found = search(&l, "トヨタ", "", 2).expect("search");
        assert_eq!(found["hits"].as_array().expect("hits").len(), 2);
        assert_eq!(found["truncated"], true);

        let found = search(&l, "該当なし", "", 1).expect("search");
        assert!(found["hits"].as_array().expect("hits").is_empty());
        assert_eq!(found["truncated"], false);
    }

    #[test]
    fn json_tools_find_structured_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("d.json"),
            r#"{"companies":{"7203":{"name":"トヨタ自動車"},"8015":{"name":"豊田通商"}},
               "relations":[{"source":{"key":"7203"},"target":{"key":"8015"}},
                            {"source":{"key":"9999"},"target":{"key":"1111"}}]}"#,
        )
        .expect("write");
        let l = lib(dir.path());
        let got = json_get(&l, "d.json", "/companies/7203", 20_000).expect("get");
        assert_eq!(got["value"]["name"], "トヨタ自動車");

        let rel = json_find(
            &l,
            &json!({"path": "d.json", "pointer": "/relations",
                    "match": [{"field": "/source/key", "value": "8015"},
                              {"field": "/target/key", "value": "8015"}]}),
        )
        .expect("find");
        assert_eq!(rel["total_matches"], 1);

        let by_name = json_find(
            &l,
            &json!({"path": "d.json", "pointer": "/companies",
                    "match": [{"field": "/name", "op": "contains", "value": "豊田"}]}),
        )
        .expect("find");
        assert_eq!(by_name["items"][0]["_key"], "8015");
    }

    /// A node holding `demo` with one peer (`peerbox`) at `url`.
    fn shared_with_peer(url: &str) -> (Shared, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let library = dir.path().join("demo-lib");
        fs::create_dir(&library).expect("library");
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "continuity", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "libraries": [{"name": "demo", "path": library}],
            "peers": [{"id": "peerbox", "role": "cognition", "url": url}]
        }))
        .expect("config");
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").expect("spool");
        (Shared::new(config, spool, 1, None), dir)
    }

    #[test]
    fn a_down_peer_contributes_no_libraries_and_is_not_called() {
        // A peer failing health probes is skipped: contacting it would only
        // stall the catalog past the caller's deadline.
        let server = kamimusuhi_testkit::FixtureServer::always(
            kamimusuhi_testkit::FixtureResponse::ok("unused"),
        )
        .expect("fixture");
        let (shared, _dir) = shared_with_peer(&format!("http://127.0.0.1:{}", server.port()));

        let (status, value) = handle(&shared, &json!({"action": "list"}));
        assert_eq!(status, 200);
        let names: Vec<&str> = value["libraries"]
            .as_array()
            .expect("libraries")
            .iter()
            .filter_map(|l| l["name"].as_str())
            .collect();
        assert_eq!(names, ["demo"]);
        assert_eq!(server.request_count(), 0, "unhealthy peer was contacted");

        let (status, _) = handle(
            &shared,
            &json!({"action": "file", "library": "remote", "path": "x"}),
        );
        assert_eq!(status, 404);
        assert_eq!(server.request_count(), 0, "unhealthy peer was called");
    }

    #[test]
    fn a_healthy_peer_contributes_its_libraries() {
        let body = json!({"libraries": [{"name": "remote", "node": "peerbox"}]}).to_string();
        let server = kamimusuhi_testkit::FixtureServer::always(
            kamimusuhi_testkit::FixtureResponse::RawHttp {
                response: format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            },
        )
        .expect("fixture");
        let (shared, _dir) = shared_with_peer(&format!("http://127.0.0.1:{}", server.port()));
        shared
            .peers
            .write()
            .expect("peers")
            .entry("peerbox".to_owned())
            .or_default()
            .record(Ok(json!({"ok": true})), 1);

        let (status, value) = handle(&shared, &json!({"action": "list"}));
        assert_eq!(status, 200);
        let names: Vec<&str> = value["libraries"]
            .as_array()
            .expect("libraries")
            .iter()
            .filter_map(|l| l["name"].as_str())
            .collect();
        assert_eq!(names, ["demo", "remote"]);
        assert_eq!(server.requests()[0].path, "/v1/library");
    }
}
