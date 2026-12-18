//! Assemble the self-contained viewer and a fixed allowlist of local files.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::Command,
};

const HERE: &str = "scripts/mio_humanoit";
const ASSETS: &str = "deploy/resident/dashboard/assets/mio";
const LOD: &str = "f481aae928db50897740e4f20cb4d90c470f4c0b26a76f12eb9f1d7b5bd22bb0";

fn section<'a>(text: &'a str, open: &str, end: &str) -> Result<&'a str> {
    let suffix = &text[text.find(open).context("missing UI section")?..];
    Ok(suffix[..suffix.find(end).context("missing UI boundary")?].trim())
}
pub fn runtime(home: &Path) -> Result<Vec<u8>> {
    let dest = Path::new(ASSETS).join("sculpt.gz");
    if !dest.try_exists()? {
        ensure!(!dest.is_symlink(), "refuse external file");
        let src = home.join("mio-build/statue/rig-490000.glb");
        ensure!(crate::assets::hash(&src)? == LOD, "invalid rig");
        let tmp = tempfile::NamedTempFile::new_in(Path::new(ASSETS))?;
        let mut gz = GzEncoder::new(tmp, Compression::new(6));
        std::io::copy(&mut fs::File::open(src)?, &mut gz)?;
        gz.finish()?.persist_noclobber(&dest)?;
    }
    ensure!(fs::metadata(&dest)?.len() <= 38_000_000, "runtime size");
    let raw = fs::read(&dest)?;
    let mut data = vec![];
    GzDecoder::new(&raw[..])
        .take(38_000_001)
        .read_to_end(&mut data)?;
    ensure!(crate::digest(&data) == LOD, "unexpected runtime mesh");
    Ok(raw)
}
pub fn build(home: &Path, stage: &Path) -> Result<Value> {
    let src = Path::new(HERE);
    let assets = Path::new(ASSETS);
    let mut template = fs::read_to_string(src.join("studio.html"))?;
    let ui = fs::read_to_string("deploy/resident/dashboard/index.html")?;
    let mut outfits = section(
        &ui,
        r#"<div class="mio-row" role="group" aria-label="衣装">"#,
        "<div class=\"mio-row\">\n          <label for=\"hMioTurn\">",
    )?
    .to_string();
    let expressions = section(
        &ui,
        r#"<div class="mio-choices" role="group" aria-label="表情">"#,
        r#"<div class="mio-choices" id="hMioGestureBar""#,
    )?;
    let mut gestures = section(
        &ui,
        r#"<div class="mio-choices" id="hMioGestureBar""#,
        "<div class=\"mio-row\">\n          <span id=\"hMioStageMode\"",
    )?
    .to_string();
    let icons: Value = serde_json::from_slice(&fs::read(src.join("icons.json"))?)?;
    for tag in [
        "sculpt", "miko", "gothic", "casual", "auto", "grace", "wave", "glasses", "welcome", "cast",
    ] {
        let svg = icons[tag].as_str().context("icon")?;
        let (section, kind, header) = if matches!(tag, "sculpt" | "miko" | "gothic" | "casual") {
            (
                &mut outfits,
                "outfit",
                r#"<svg viewBox="0 0 64 60" aria-hidden="true">"#,
            )
        } else {
            (
                &mut gestures,
                "gesture",
                r#"<svg viewBox="0 0 28 28" aria-hidden="true" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round" stroke-linejoin="round">"#,
            )
        };
        let anchor = format!("<button data-mio-{kind}=\"{tag}\"");
        ensure!(section.matches(&anchor).count() == 1, "missing {tag}");
        let pos = section.find(&anchor).context("icon target")?;
        let end = pos + section[pos..].find('>').context("missing bracket")? + 1;
        section.insert_str(end, &format!("{header}{svg}</svg>"));
    }
    let reactions = [
        section(&ui, "const MIO_LINES = {", "let mioPlayer = null;")?,
        "let mioPlayer = null;",
        section(
            &ui,
            "function setMioSpeech(",
            "function syncMioCharacterState(",
        )?,
        section(
            &ui,
            "function mioTriggerReaction(",
            "function initMioCharacterStage(",
        )?,
    ]
    .join("\n");
    ensure!(
        [
            "fetch(",
            "navigator.",
            "document.cookie",
            "WebSocket",
            "XMLHttpRequest"
        ]
        .iter()
        .all(|x| !reactions.contains(x)),
        "unexpected network access in reaction code"
    );
    let styles =
        fs::read_to_string(src.join("studio.css"))? + &fs::read_to_string(src.join("hands.css"))?;
    let runtime = runtime(home)?;
    let source = fs::read_to_string(assets.join("humanoit.js"))?.replace("</script", "<\\/script");
    for (token, data) in [
        ("/* STYLES */", styles),
        ("<!-- LAKE -->", fs::read_to_string(src.join("night.svg"))?),
        (
            "{{ STILL }}",
            STANDARD.encode(fs::read(assets.join("portrait.webp"))?),
        ),
        ("<!-- OUTFITS -->", outfits),
        ("<!-- EXPRESSIONS -->", expressions.into()),
        ("<!-- GESTURES -->", gestures),
        ("/* REACTIONS */", reactions),
        ("/* ENGINE */", source),
        ("{{ SCULPT }}", STANDARD.encode(&runtime)),
    ] {
        ensure!(
            template.matches(token).count() == 1,
            "template marker {token}"
        );
        template = template.replacen(token, &data, 1);
    }
    let out = stage.join("Mio.html");
    fs::File::create_new(out)?.write_all(template.as_bytes())?;
    Ok(json!({"bytes":template.len(),"sha256":crate::digest(template.as_bytes()),"rig_sha256":LOD}))
}

const FILES: [&str; 17] = [
    "Mio.html",
    "Mio.glb",
    "Mio-Detail.glb",
    "Mio.blend",
    "Mio-Parts.glb",
    "Mio-Hands.png",
    "Mio-WebGL.png",
    "Mio-Blender.png",
    "Mio-motion.mp4",
    "parts.json",
    "rig-check.json",
    "blender-check.json",
    "Detail-rig-check.json",
    "Detail-blender-check.json",
    "native-check.json",
    "README.md",
    "LICENSES.md",
];

pub fn zip(dir: &Path, stage: &Path) -> Result<Value> {
    let list = stage.join("contents");
    fs::create_dir(&list)?;
    for name in FILES {
        let src = match name {
            "README.md" => Path::new(HERE).join("VIEWER.md"),
            "LICENSES.md" => Path::new(HERE).join(name),
            _ => dir.join(name),
        };
        ensure!(
            !src.is_symlink() && src.is_file(),
            "expected a local {name}"
        );
        let dst = list.join(name);
        if fs::hard_link(&src, &dst).is_err() {
            fs::copy(&src, &dst)?;
        }
    }
    archive(&list, &stage.canonicalize()?.join("Mio-3D.zip"), &FILES)
}

pub fn masters(home: &Path, stage: &Path) -> Result<Value> {
    let list = stage.join("masters");
    let sub = "mio-build/statue";
    fs::create_dir_all(list.join(sub))?;
    const MASTER: [&str; 6] = [
        "mio-build/statue/rig-490000.glb",
        "mio-build/statue/rig-0.glb",
        "mio-build/statue/features.glb",
        "SHA256SUMS",
        "README.md",
        "LICENSES.md",
    ];
    let mut check = String::new();
    let digests = [
        LOD,
        "8eb8322b97db252778f6e9ca674d25a582031a6193ddae6b97ac28be910108dd",
        "3703cb9a7b20c8c4fc8544fd98361a57947b474058abf523a8140025739e5c60",
    ];
    for (name, digest) in MASTER.iter().zip(digests) {
        let src = home.join(name);
        ensure!(
            !src.is_symlink() && src.is_file() && crate::assets::hash(&src)? == digest,
            "master mismatch {name}"
        );
        let dst = list.join(name);
        if fs::hard_link(&src, &dst).is_err() {
            fs::copy(&src, &dst)?;
        }
        check.push_str(&format!("{digest}  {name}\n"));
    }
    fs::write(list.join("SHA256SUMS"), check)?;
    fs::copy(Path::new(HERE).join("BUILD.md"), list.join("README.md"))?;
    fs::copy(
        Path::new(HERE).join("LICENSES.md"),
        list.join("LICENSES.md"),
    )?;
    // Normalize only the metadata files we just wrote, never hard-linked artwork.
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_552_000);
    for name in &MASTER[3..] {
        fs::File::options()
            .write(true)
            .open(list.join(name))?
            .set_modified(modified)?;
    }
    archive(
        &list,
        &stage.canonicalize()?.join("Mio-Masters.zip"),
        &MASTER,
    )
}

fn archive(list: &Path, dest: &Path, files: &[&str]) -> Result<Value> {
    let run = |exe: &str| {
        let mut c = Command::new(exe);
        c.current_dir(list).env_clear().env("PATH", "/usr/bin:/bin");
        c
    };
    ensure!(
        run("/usr/bin/zip")
            .args(["-q", "-X", "-5"])
            .arg(dest)
            .args(files)
            .status()?
            .success(),
        "zip"
    );
    ensure!(
        run("/usr/bin/unzip")
            .arg("-tqq")
            .arg(dest)
            .status()?
            .success(),
        "zip CRC"
    );
    let names = run("/usr/bin/unzip").arg("-Z1").arg(dest).output()?;
    ensure!(
        names.status.success()
            && String::from_utf8(names.stdout)?
                .lines()
                .eq(files.iter().copied()),
        "zip entries"
    );
    Ok(
        json!({"bytes":fs::metadata(dest)?.len(),"entries":files.len(),"sha256":crate::assets::hash(dest)?}),
    )
}

/// Exercise the two external GLB readers against the actual exported files.
/// The temporary page has no server and receives only the selected local GLB.
pub fn test_motion(home: &Path, dir: &Path) -> Result<Value> {
    let tool = home.join("mio-build/sculpt-io.js");
    ensure!(
        tool.is_file() && !tool.is_symlink(),
        "scripts/mio_humanoit/build.sh --tools を実行してください"
    );
    let script = fs::read_to_string(tool)?.replace("</script", "<\\/script");
    let scratch = tempfile::Builder::new()
        .prefix("mio-verify-")
        .tempdir_in("/tmp")?;
    let index = scratch.path().join("Mio.html");
    fs::write(
        &index,
        format!(
            r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; img-src data: blob:; connect-src blob: data:"><title>澪 3D</title><input type="file" id="take"><script>{script}</script>"#
        ),
    )?;
    let url = format!("file://{}", index.canonicalize()?.display());
    let mut report = json!({});
    for (name, n) in [("Mio.glb", 696347), ("Mio-Detail.glb", 5591852)] {
        let path = dir.join(name);
        ensure!(
            path.is_file() && !path.is_symlink() && fs::metadata(&path)?.len() < 260_000_000,
            "missing {name}"
        );
        let mut page = crate::browser::Page::motion(&url)?;
        let root = page.call("DOM.getDocument", json!({"depth":1}))?;
        let input = page.call(
            "DOM.querySelector",
            json!({"nodeId":root["root"]["nodeId"],"selector":"#take"}),
        )?;
        page.call(
            "DOM.setFileInputFiles",
            json!({"nodeId":input["nodeId"],"files":[path.canonicalize()?]}),
        )?;
        let stats=page.eval("(async()=>window.SculptIO.verify(await document.querySelector('#take').files[0].arrayBuffer()))()")?;
        ensure!(
            stats["bones"] == 91
                && stats["meshes"] == 125
                && stats["shapes"] == 52
                && stats["triangles"] == n
                && stats["guides"] == 24
                && stats["clips"][3][0] == "Mio_FingerIsolation"
                && stats["clips"][3][2] == 30
                && stats["humanoit"]["frames"] == 181
                && stats["humanoit"]["fps"] == 30,
            "animation mismatch"
        );
        ensure!(page.posts.is_empty(), "unexpected post");
        eprintln!("PASS {name} · Humanoit + Three.js");
        report[name] = json!({"sha256":crate::assets::hash(&path)?,"verified":stats});
    }
    Ok(report)
}
