//! Real loopback / file UI tests against the newly launched QA page only.
use crate::browser::Page;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path, thread, time::Duration};

fn scene(page: &mut Page) -> Result<Value> {
    let stats = page.eval("hMio3d.stats")?;
    ensure!(
        stats["variant"] == "tripo"
            && stats["bones"] == 91
            && stats["triangles"].as_u64() >= Some(600000)
            && stats["calls"].as_u64() > Some(40),
        "incomplete 3D {}",
        stats["variant"]
    );
    ensure!(
        page.eval(
            "document.querySelectorAll('#hMioPuppetCanvas,#hMioIdleVideo,#hMioClassicBtn').length"
        )? == 0,
        "obsolete fallback rendered"
    );
    Ok(
        json!({"variant":stats["variant"],"triangles":stats["triangles"],"bones":stats["bones"],"draw_calls":stats["calls"],"software_gl":stats["simplified"]}),
    )
}
fn hands(page: &mut Page, dir: &Path, mobile: bool) -> Result<()> {
    page.click("#hMioHands summary")?;
    let digits = ["thumb", "index", "middle", "ring", "pinky"];
    for side in ["R", "L"] {
        page.click(&format!("[data-mio-hand='{side}']"))?;
        page.until(&format!("hMio3d.stats.study==='{side}'"))?;
        ensure!(
            page.eval("document.querySelectorAll('.mio-digits input').length")? == 5,
            "finger selection"
        );
        if mobile {
            page.until("hMio3d.getBoundingClientRect().top>=-1 && hMio3d.getBoundingClientRect().bottom<=innerHeight+1")?;
        }
        for (k, name) in digits.iter().enumerate() {
            let old = page.eval("hMio3d.stats.frame")?;
            let value = (if side == "R" { 42 } else { 23 }) + k;
            page.fill(&format!("[data-digit='{name}']"), &value.to_string())?;
            page.until(&format!("hMio3d.stats.frame>{old}"))?;
        }
        if mobile {
            page.screenshot(&dir.join(format!("Mio-{side}-mobile.png")))?;
        }
    }
    page.click("[data-mio-hand='R']")?;
    page.until("hMio3d.stats.study==='R'")?;
    ensure!(page.eval("[...document.querySelectorAll('.mio-digits input')].every((el,i)=>Number(el.value)===42+i)")?==true,"hand state crossed sides");
    page.click("#hMioRelease")?;
    page.until("!hMio3d.stats.study")?;
    page.click("#hMioHands summary")?;
    Ok(())
}
fn portable(dir: &Path, art: &Path, mobile: bool) -> Result<Value> {
    let url = format!(
        "file://{}",
        art.join("Mio.html")
            .canonicalize()?
            .to_str()
            .context("local file URL")?
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('#', "%23")
            .replace('?', "%3F")
    );
    let (w, h) = if mobile { (390, 844) } else { (1440, 944) };
    let mut page = Page::open(&url, w, h, mobile)?;
    let mut report = scene(&mut page)?;
    ensure!(page.eval("document.body.scrollWidth<=innerWidth+1 && document.querySelector('.console').scrollWidth<=document.querySelector('.console').clientWidth+1")?==true,"horizontal overflow");
    page.screenshot(&dir.join(if mobile {
        "Mio-studio-mobile.png"
    } else {
        "Mio-studio.png"
    }))?;
    hands(&mut page, dir, mobile)?;
    page.click("[data-mio-view='face']")?;
    page.click("[data-mio-outfit='gothic']")?;
    page.click("[data-mio-mode='blush']")?;
    page.until("hMioStage.dataset.expression==='blush' && hMioPin.value==='gothic_bow'")?;
    page.click("#hMioGlasses")?;
    page.until("!hMioGlasses.checked")?;
    page.call("Page.reload", json!({"ignoreCache":true}))?;
    page.until("document.getElementById('hMio3d')?.stats?.frame>1 && !hMioGlasses.checked && hMioPin.value==='gothic_bow'")?;
    page.click("#hMioReset")?;
    page.until(
        "hMioGlasses.checked && hMioPin.value==='crystal' && hMio3d.stats.variant==='tripo'",
    )?;
    if !mobile {
        page.fill("#line", "<svg>水面の月</svg>")?;
        page.click("#lineForm button")?;
        page.until(
            "hMioSpeech.textContent==='<svg>水面の月</svg>' && !hMioSpeech.querySelector('svg')",
        )?;
        for view in ["face", "full", "portrait"] {
            page.click(&format!("[data-mio-view='{view}']"))?;
        }
        for gesture in ["grace", "wave", "glasses", "welcome", "cast"] {
            page.click(&format!("[data-mio-gesture='{gesture}']"))?;
            page.until(&format!("hMioStage.dataset.gesture==='{gesture}'"))?;
        }
        pause(&mut page)?;
    }
    ensure!(
        page.files.iter().all(|f| f == "/") && page.posts.is_empty(),
        "offline viewer network"
    );
    report["width"] = json!(w);
    report["height"] = json!(h);
    report["fingers"] = json!(10);
    report["outgoing"] = json!(0);
    eprintln!("PASS file viewer {w}x{h} · ten independent controls, outfit recovery, no network");
    Ok(report)
}
fn pause(p: &mut Page) -> Result<()> {
    p.click("#hMioPause")?;
    let frame = p.eval("hMio3d.stats.frame")?;
    thread::sleep(Duration::from_millis(260));
    ensure!(
        p.eval("hMio3d.stats.frame")? == frame,
        "animation advanced while paused"
    );
    p.click("#hMioPause")?;
    p.until(&format!("hMio3d.stats.frame>{frame}"))
}
fn directory() -> Result<&'static Path> {
    let dir = Path::new("artifacts/mio-humanoit/checks");
    fs::create_dir_all(dir)?;
    Ok(dir)
}
pub fn viewer(art: &Path) -> Result<Value> {
    let dir = directory()?;
    Ok(json!({"desktop":portable(dir,art,false)?,"mobile":portable(dir,art,true)?}))
}

/// Limit QA to a disposable local test node. No chat message is submitted.
pub fn dashboard(url: &str) -> Result<Value> {
    ensure!(
        url.starts_with("http://127.0.0.1:"),
        "expected a loopback test node"
    );
    let mut page = Page::open(url, 1360, 900, false)?;
    let dir = directory()?;
    let shape = page.eval("hMio3d.stats.variant || 'wardrobe'")?;
    let mut report = json!({"variant":shape});
    if shape == "tripo" {
        report = scene(&mut page)?;
        page.click("#hMioWardrobeBtn")?;
        page.until("!hMioSettings.hidden")?;
        hands(&mut page, dir, false)?;
        page.click("#hMioDone")?;
        report["fingers"] = json!(10);
    } else {
        page.until("hMioStage.dataset.variant==='wardrobe' && hMioHands.hidden && document.querySelector('[data-mio-outfit=sculpt]').hidden")?;
        ensure!(
            page.eval("hMio3d.stats.triangles>1000 && !hMio3d.hidden")? == true,
            "3D wardrobe missing"
        );
    }
    page.screenshot(&dir.join("Mio-dashboard.png"))?;
    pause(&mut page)?;
    ensure!(
        !page.posts.iter().any(|path| path == "/v1/kamimusuhi/talk"),
        "unexpected chat"
    );
    Ok(report)
}
