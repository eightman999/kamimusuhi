//! Bounded OpenAlex traversal. Treat identifiers, titles and links returned by
//! the service as data. Only the fixed API origin can be contacted here.
use super::*;

fn endpoint(resource: &str) -> Result<Url> {
    Ok(Url::parse(&format!("https://api.openalex.org/{resource}"))?)
}
fn id(raw: &str, prefix: char) -> Option<String> {
    let raw = raw.strip_prefix("https://openalex.org/").unwrap_or(raw);
    let digits = raw.strip_prefix([prefix, prefix.to_ascii_lowercase()])?;
    (!digits.is_empty() && digits.len() <= 24 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{prefix}{digits}"))
}
fn doi(s: &str) -> Option<&str> {
    let s = s
        .strip_prefix("https://doi.org/")
        .or_else(|| s.strip_prefix("doi:"))
        .unwrap_or(s);
    let (reg, name) = s.strip_prefix("10.")?.split_once('/')?;
    (!reg.is_empty()
        && reg.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        && !name.split('/').any(|p| matches!(p, "." | "..")))
    .then_some(s)
}
fn request(net: &mut dyn Fetch, url: Url) -> Result<Value> {
    let doc = net.get(url)?;
    ensure!(
        doc.url.origin() == endpoint("")?.origin() && doc.bytes.len() as u64 <= MAX_TEXT,
        "unexpected OpenAlex response"
    );
    let body: Value = serde_json::from_slice(&doc.bytes)?;
    ensure!(
        body.is_object() && body.get("error").is_none(),
        "OpenAlex query failed"
    );
    Ok(body)
}
fn many(net: &mut dyn Fetch, mut url: Url, limit: usize) -> Result<Vec<Value>> {
    url.query_pairs_mut()
        .append_pair("per_page", &limit.to_string());
    let mut data = request(net, url)?;
    let Value::Array(mut values) = data["results"].take() else {
        bail!("missing OpenAlex results")
    };
    values.truncate(limit);
    Ok(values)
}
fn works(net: &mut dyn Fetch, filter: &str, limit: usize) -> Result<Vec<Value>> {
    let mut url = endpoint("works")?;
    url.query_pairs_mut()
        .append_pair("filter", filter)
        .append_pair("sort", "cited_by_count:desc")
        .append_pair(
            "select",
            "id,display_name,publication_year,doi,cited_by_count,best_oa_location",
        );
    many(net, url, limit)
}

fn resolve(net: &mut dyn Fetch, key: &str, limit: usize) -> Result<Vec<Value>> {
    let mut url = endpoint("works")?;
    if let Some(wid) = id(key, 'W') {
        url.path_segments_mut().unwrap().push(&wid);
    } else if let Some(s) = doi(key) {
        url.path_segments_mut()
            .unwrap()
            .extend(["https:", "", "doi.org"])
            .extend(s.split('/'));
    } else {
        let title = one_line(&key.replace([',', '|', ':', '+', '!'], " "));
        ensure!(!title.is_empty(), "empty title");
        return works(net, &format!("title.search:{title}"), limit);
    }
    Ok(vec![request(net, url)?])
}
fn author(net: &mut dyn Fetch, key: &str, notes: &mut Vec<String>) -> Result<String> {
    if let Some(aid) = id(key, 'A') {
        return Ok(aid);
    }
    let mut url = endpoint("authors")?;
    url.query_pairs_mut().append_pair("search", key);
    let results = many(net, url, 5)?;
    let mut chosen = None;
    for a in results {
        let aid = a["id"]
            .as_str()
            .and_then(|v| id(v, 'A'))
            .context("invalid OpenAlex author id")?;
        let name = one_line(a["display_name"].as_str().unwrap_or(""));
        let label = if chosen.is_some() {
            "candidate"
        } else {
            "author"
        };
        notes.push(format!("# {label}\t{aid}\t{name}"));
        chosen.get_or_insert(aid);
    }
    chosen.context("no matching author")
}
fn hit(w: &Value) -> Result<Value> {
    let wid = w["id"]
        .as_str()
        .and_then(|v| id(v, 'W'))
        .context("invalid OpenAlex work id")?;
    let title = one_line(w["display_name"].as_str().unwrap_or(""));
    let url = w["doi"]
        .as_str()
        .and_then(doi)
        .and_then(|s| net::parse(&format!("https://doi.org/{s}")).ok())
        .map_or_else(|| format!("https://openalex.org/{wid}"), String::from);
    let mut record = json!({"title":title,"url":url,"id":wid,
        "year":w["publication_year"].as_u64(),"citations":w["cited_by_count"].as_u64()});
    if let Some(u) = w["best_oa_location"]["pdf_url"]
        .as_str()
        .and_then(|s| net::parse(s).ok())
        && u.as_str() != url
    {
        record["also"] = json!([u.as_str()]);
    }
    Ok(record)
}
pub(super) fn run(net: &mut dyn Fetch, topic: Option<&Path>, args: &Value) -> Result<String> {
    let key = field(args, "target")?;
    ensure!(key.len() <= 1024, "target too long");
    let cmd = field(args, "mode")?;
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
    let mut lines = Vec::new();
    let result = match cmd {
        "find" => resolve(net, key, limit)?,
        "author" => {
            let aid = author(net, key, &mut lines)?;
            works(net, &format!("authorships.author.id:{aid}"), limit)?
        }
        "refs" | "cites" => {
            let wid = if let Some(wid) = id(key, 'W') {
                wid
            } else {
                let first = resolve(net, key, 1)?
                    .into_iter()
                    .next()
                    .context("no matching work")?;
                let reference = hit(&first)?;
                lines.push(format!("# seed\t{reference}"));
                field(&reference, "id")?.to_string()
            };
            let direction = if cmd == "refs" { "cited_by" } else { "cites" };
            works(net, &format!("{direction}:{wid}"), limit)?
        }
        _ => bail!("unknown query"),
    };
    let hits = result.iter().map(hit).collect::<Result<Vec<_>>>()?;
    lines.push(format!("# {cmd}\t{} hits", hits.len()));
    lines.extend(hits.iter().map(Value::to_string));
    if let Some(path) = topic {
        let _lock = acquire(path)?;
        let round = args["round"].as_u64().unwrap_or(1).clamp(1, 50);
        let row = json!({"round":round,"by":"kamimusuhi","method":cmd,"query":key,"hits":hits});
        append(&path.join("queries.jsonl"), &row.to_string())?;
    }
    Ok(lines.join("\n"))
}
