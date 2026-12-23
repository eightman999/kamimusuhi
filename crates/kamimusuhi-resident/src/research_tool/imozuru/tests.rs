use super::*;
use std::collections::VecDeque;

#[derive(Default)]
struct Fixture {
    pages: VecDeque<(&'static str, String)>,
    urls: Vec<Url>,
}
impl Fetch for Fixture {
    fn get(&mut self, url: Url) -> Result<Document> {
        self.urls.push(url.clone());
        let (mime, body) = self.pages.pop_front().context("fixture offline")?;
        Ok(Document {
            url,
            mime: mime.into(),
            bytes: body.into_bytes(),
        })
    }
}
impl Fixture {
    fn run(&mut self, root: &Path, action: &str, mut args: Value) -> Result<String> {
        args["topic"] = json!("demo");
        execute(
            root,
            action,
            &args,
            self,
            Instant::now() + Duration::from_secs(10),
        )
    }
}

#[test]
fn fetch_keeps_originals_and_records_failures() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("demo");
    let html = format!(
        "<html><head><title>head</title></head><p>{}</p><script>ignored</script></html>",
        "研究資料 &amp; 記録".repeat(150)
    );
    let mut net = Fixture::default();
    for _ in 0..2 {
        net.pages.push_back(("text/html", html.clone()));
    }
    let args = json!({"url":"https://example.org/post","name":"paper"});
    for _ in 0..2 {
        net.run(root.path(), "fetch", args.clone())?;
    }
    assert_eq!(text(&dir.join("sources/paper.html"))?, html);
    let body = text(&dir.join("sources/paper-2.md"))?;
    assert!(body.contains("研究資料 & 記録") && !body.contains("ignored"));
    net.pages
        .push_back(("text/html", "Access denied".repeat(150)));
    assert!(net.run(root.path(), "fetch", args).is_err());
    let log = text(&dir.join("fetch-log.jsonl"))?;
    assert_eq!(log.lines().count(), 3);
    assert!(log.lines().last().unwrap().contains("FAIL"));
    assert!(!dir.join("sources/paper-3.md").exists());
    Ok(())
}

#[test]
fn report_checks_sign_omission_hash_and_html() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("demo");
    fs::create_dir_all(dir.join("inbox"))?;
    fs::write(
        dir.join("inbox/paper.txt"),
        format!(
            "結果は − 12 程度の差。<b>記録</b>\n{}",
            "測定例\n".repeat(300)
        ),
    )?;
    let mut net = Fixture::default();
    net.run(root.path(), "ingest", json!({"file":"inbox/paper.txt"}))?;
    let quote = json!({"file":"paper.md","line":1,"text":"− 12…差。"});
    let mut data = json!({"title":"<script>","question":"何が変わったか","stopped":"資料終了",
        "claims":[{"claim":"差がある","status":"根拠あり","quotes":[quote]}]});
    let input = dir.join("extracts.json");
    fs::write(&input, data.to_string())?;
    net.run(root.path(), "report", json!({}))?;
    let html = text(&dir.join("report.html"))?;
    assert!(
        html.contains("&lt;script&gt;") && !html.contains("<script>") && html.contains("&lt;b&gt;")
    );
    for bad in ["12…差。", "差。…結果", "…"] {
        data["claims"][0]["quotes"][0]["text"] = json!(bad);
        fs::write(&input, data.to_string())?;
        assert!(net.run(root.path(), "report", json!({})).is_err());
    }
    assert!(!dir.join("report-2.html").exists());
    let level = json!({"summary":[{"text":"差がある","quotes":[quote]}]});
    data["levels"] = json!({"lv1":level,"lv2":level,"lv3":level});
    data["claims"] = json!([]);
    fs::write(dir.join("digest.json"), data.to_string())?;
    net.run(root.path(), "digest", json!({}))?;
    append(&dir.join("sources/paper.md"), "changed")?;
    let err = net.run(root.path(), "digest", json!({})).unwrap_err();
    assert!(err.to_string().contains("changed source"));
    assert!(!dir.join("digest-2.html").exists());
    Ok(())
}

#[test]
fn citation_directions_and_untrusted_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut net = Fixture::default();
    let works = json!({"results":[{"id":"https://openalex.org/W9","display_name":"研究","best_oa_location":{"pdf_url":"file:///outside"}}]});
    for (mode, target, filter) in [
        ("refs", "W42", "cited_by:W42"),
        ("cites", "W42", "cites:W42"),
        ("author", "A3", "authorships.author.id:A3"),
        ("find", "研究", "title.search:研究"),
    ] {
        net.pages.push_back(("application/json", works.to_string()));
        let out = net.run(
            root.path(),
            "chain",
            json!({"mode":mode,"target":target,"limit":1}),
        )?;
        assert!(out.contains("W9") && !out.contains("file:"));
        let url = net.urls.last().unwrap();
        assert_eq!(url.host_str(), Some("api.openalex.org"));
        assert!(url.query_pairs().any(|(k, v)| k == "filter" && v == filter));
    }
    assert_eq!(
        text(&root.path().join("demo/queries.jsonl"))?
            .lines()
            .count(),
        4
    );
    Ok(())
}

#[test]
fn feed_update_is_deduplicated_and_failure_does_not_advance() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("demo");
    let mut net = Fixture::default();
    let now = util::iso8601(util::unix_now());
    let xml = format!(
        r#"<feed><entry><title>A &amp; B</title><link href="/a"/><updated>{now}</updated></entry></feed>"#
    );
    net.pages.push_back((
        "text/html",
        r#"<link rel="alternate" href="/feed" type="application/atom+xml">"#.into(),
    ));
    for _ in 0..4 {
        net.pages.push_back(("application/atom+xml", xml.clone()));
    }
    net.run(
        root.path(),
        "watch_add",
        json!({"url":"https://example.org/"}),
    )?;
    assert!(
        net.run(root.path(), "watch_list", json!({}))?
            .contains("https://example.org/feed")
    );
    for (fresh, n) in [(false, 1), (false, 0), (true, 1)] {
        let out = net.run(root.path(), "watch_check", json!({"fresh":fresh}))?;
        assert!(out.contains(&format!("新着 {n} 件")) && out.contains("https://example.org/a"));
    }
    let saved = text(&dir.join("watch-state.json"))?;
    for bad in ["<!DOCTYPE rss><rss/>", "<rss><channel>", "<html/>"] {
        net.pages.push_back(("application/rss+xml", bad.into()));
        assert!(net.run(root.path(), "watch_check", json!({})).is_err());
        assert_eq!(text(&dir.join("watch-state.json"))?, saved);
    }
    let rss = format!(
        "<rss><channel><item><title>研究</title><link>https://example.org/b</link><pubDate>{now}</pubDate></item></channel></rss>"
    );
    net.pages.push_back(("application/rss+xml", rss));
    assert!(
        net.run(root.path(), "watch_check", json!({}))?
            .contains("新着 1 件")
    );
    assert_eq!(dir.join("watch").read_dir()?.count(), 7);
    Ok(())
}

#[test]
fn rejects_linked_or_out_of_topic_documents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("demo");
    fs::create_dir(&dir)?;
    let mut net = Fixture::default();
    fs::write(root.path().join("outside.txt"), "data".repeat(400))?;
    for input in ["../outside.txt", "/outside.txt", ".private/file.md"] {
        assert!(
            net.run(root.path(), "ingest", json!({"file":input}))
                .is_err()
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.path(), dir.join("linked"))?;
        assert!(
            net.run(root.path(), "ingest", json!({"file":"linked/outside.txt"}))
                .is_err()
        );
    }
    assert!(!dir.join("sources").exists());
    Ok(())
}
