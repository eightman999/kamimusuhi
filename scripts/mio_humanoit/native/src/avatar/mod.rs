//! Local, embedded 3D authoring assets and offline viewer.
mod glb;
mod motion;
mod parts;
mod publish;
mod viewer;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::fs;
const ORIGINAL: &str = "119ed7bee3a878a233d4a510504abda241fe812b66811804fae0d90544326ca1";
const PARTS: [&str; 31] = [
    "Hair_and_ears",
    "Fox_tail",
    "Sleeve_R",
    "Sleeve_L_and_obi",
    "Pleats",
    "Leg_L",
    "Kimono",
    "Leg_R",
    "Boot_L",
    "Boot_R",
    "Under_pleats",
    "Hair_jewel",
    "Face_and_neck",
    "Lower_obi",
    "Back_fold",
    "Raised_hand",
    "Lower_hand",
    "Cord_R",
    "Shoulder_R",
    "Shoulder_L",
    "Boot_cord_R",
    "Boot_cord_L",
    "Inner_hem",
    "Collarbone",
    "Fingertips_R",
    "Choker",
    "Ring_tip_L",
    "Upper_obi",
    "Obi_end",
    "Obi_back",
    "Boot_tip_R",
];
const FINGERS: [&str; 5] = ["Thumb", "Index", "Middle", "Ring", "Little"];
pub fn run(opt: &crate::Opt) -> Result<Value> {
    let dir = &opt.out;
    if opt.mode == "--avatar-motion" {
        return viewer::test_motion(&opt.home, dir);
    }
    if opt.mode == "--avatar-check" {
        let mut report = serde_json::json!({});
        for name in ["Mio.glb", "Mio-Detail.glb"] {
            let result = motion::verify(&dir.join(name)).with_context(|| format!("検証 {name}"))?;
            eprintln!(
                "PASS {name} {} triangles, ten independent fingers",
                result["triangles"]
            );
            report[name] = result;
        }
        return Ok(report);
    }
    fs::create_dir_all(dir)?;
    let tmp = tempfile::tempdir_in(dir)?;
    let stage = tmp.path();
    let (report, files) = match opt.mode.as_str() {
        "--avatar-runtime" => {
            return Ok(serde_json::json!({"bytes":viewer::runtime(&opt.home)?.len()}));
        }
        "--avatar-viewer" => (viewer::build(&opt.home, stage)?, vec!["Mio.html"]),
        "--avatar-masters" => (viewer::masters(&opt.home, stage)?, vec!["Mio-Masters.zip"]),
        "--avatar-zip" => (viewer::zip(dir, stage)?, vec!["Mio-3D.zip"]),
        "--avatar-parts" => {
            let file = if opt.target.as_os_str().is_empty() {
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .context("HOME")?
                    .join("Downloads/anime girl 3d model.glb")
            } else {
                opt.target.clone()
            };
            (
                parts::split(&file, stage)?,
                vec!["Mio-Parts.glb", "parts.json"],
            )
        }
        "--avatar-assemble" => {
            let src = opt.home.join("mio-build/statue");
            let mut files = vec![];
            for (level, name) in [(490000, "Mio.glb"), (0, "Mio-Detail.glb")] {
                publish::assemble(&src, level, &stage.join(name))?;
                files.push(name);
            }
            (serde_json::json!({"assembled":files}), files)
        }
        _ => anyhow::bail!("unknown avatar action"),
    };
    for name in &files {
        let dest = dir.join(name);
        ensure!(
            !dest.is_symlink()
                && (!dest.try_exists()?
                    || crate::assets::hash(&dest)? == crate::assets::hash(&stage.join(name))?),
            "既存の {} を保持します。別の --avatar-out を指定してください",
            dest.display()
        );
    }
    for name in files {
        let dest = dir.join(name);
        if !dest.try_exists()? {
            fs::hard_link(stage.join(name), dest)?;
        }
    }
    Ok(report)
}
