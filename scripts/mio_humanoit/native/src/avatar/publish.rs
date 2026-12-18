//! Reuse the matching rig and either body density. The morph/animation GLB
//! is authoritative for the skeleton. Do not weld or re-quantize the fingers.
use super::{
    ORIGINAL,
    glb::{Glb, array, index, label, push, u16le},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};

fn joints<'a>(doc: &'a Value, skin: &Value) -> Result<Vec<&'a str>> {
    array(&skin["joints"])?
        .iter()
        .map(|j| label(&doc["nodes"][index(j)?]))
        .collect()
}

pub fn assemble(src: &Path, level: usize, dest: &Path) -> Result<()> {
    let body = Glb::read(&src.join(format!("rig-{level}.glb")))?;
    let mut out = Glb::read(&src.join("features.glb"))?;
    let mut skin = out.doc["skins"][0].clone();
    let names = joints(&out.doc, &skin)?;
    ensure!(
        names.len() == 91 && names == joints(&body.doc, &body.doc["skins"][0])?,
        "skeleton mismatch"
    );
    let bind = out.data(&skin["inverseBindMatrices"])?.bytes;
    for s in array(&out.doc["skins"])? {
        ensure!(
            s["joints"] == skin["joints"] && out.data(&s["inverseBindMatrices"])?.bytes == bind,
            "inconsistent bindings"
        );
    }
    skin["name"] = json!("Mio");
    out.doc["skins"] = json!([skin]);
    for n in out.doc["nodes"].as_array_mut().context("nodes")? {
        if !n["skin"].is_null() {
            n["skin"] = json!(0);
        }
    }
    out.doc["asset"]["generator"] = json!("Mio / Humanoit sculpt");
    out.doc["asset"]["extras"] = json!({"sourceSha256":ORIGINAL,"modelHeight":1.66});
    let extensions: BTreeSet<_> = [&out.doc, &body.doc]
        .into_iter()
        .flat_map(|d| d["extensionsUsed"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    out.doc["extensionsUsed"] = json!(extensions);
    let mat = out.doc["materials"].as_array_mut().context("materials")?;
    let base = mat.len();
    mat.extend(array(&body.doc["materials"])?.iter().cloned());
    let scene = out.doc["scene"].as_u64().unwrap_or_default() as usize;
    for node in array(&body.doc["nodes"])?
        .iter()
        .filter(|n| !n["mesh"].is_null())
    {
        let name = label(node)?;
        let p = body.primitive(index(&node["mesh"])?)?;
        let a = &p["attributes"];
        let mut pos = body.data(&a["POSITION"])?.points()?;
        let norm = body.data(&a["NORMAL"])?.points()?;
        let ids = body.data(&p["indices"])?.indices(pos.len())?;
        let mut attrs = json!({});
        for (key, kind, normal) in [
            ("COLOR_0", 5123, true),
            ("JOINTS_0", 5121, false),
            ("WEIGHTS_0", 5123, true),
        ] {
            let attr = body.data(&a[key])?;
            let bytes = attr.expect(kind, 4)?;
            ensure!(attr.n == pos.len(), "attribute length");
            if key == "WEIGHTS_0" {
                ensure!(
                    bytes.chunks_exact(8).all(|w| w
                        .chunks_exact(2)
                        .map(|p| u32::from(u16le(p)))
                        .sum::<u32>()
                        == 65535),
                    "skin weights"
                );
            }
            attrs[key] = json!(out.accessor(bytes, kind, "VEC4", pos.len(), normal)?);
        }
        for x in pos.iter_mut().flatten() {
            *x *= 1.66_f32;
        }
        let ix = out.mesh(
            name,
            &pos,
            &norm,
            &ids,
            base + index(&p["material"])?,
            attrs,
        )?;
        let node = push(
            &mut out.doc["nodes"],
            json!({"name":name,"mesh":ix,"skin":0}),
        )?;
        push(&mut out.doc["scenes"][scene]["nodes"], json!(node))?;
    }
    ensure!(array(&out.doc["meshes"])?.len() == 125, "mesh count");
    out.write(fs::File::create_new(dest)?)
}
