//! Evaluate the exported animation samplers, full joint hierarchy and inverse
//! bind matrices. A separate pass applies the resulting skinning deltas to
//! actual vertices (including the narrow wrist and garment interfaces).
use super::{
    FINGERS, ORIGINAL,
    glb::{self, Glb, array, float, index, label, point, u16le},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

type Matrix = [f64; 16];
type Quat = [f64; 4];
const ID: Quat = [0., 0., 0., 1.];
const SHAPES: [&str; 12] = [
    "Blink",
    "Wink_R",
    "Smile",
    "JawOpen",
    "MouthFunnel",
    "Concern",
    "Surprised",
    "Focus",
    "Happy",
    "Angry",
    "Thinking",
    "Blush",
];
fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| (0..4).map(|k| a[i % 4 + 4 * k] * b[i / 4 * 4 + k]).sum())
}
fn matrix([x, y, z, w]: Quat, p: [f64; 3]) -> Matrix {
    [
        1. - 2. * (y * y + z * z),
        2. * (x * y + z * w),
        2. * (x * z - y * w),
        0.,
        2. * (x * y - z * w),
        1. - 2. * (x * x + z * z),
        2. * (y * z + x * w),
        0.,
        2. * (x * z + y * w),
        2. * (y * z - x * w),
        1. - 2. * (x * x + y * y),
        0.,
        p[0],
        p[1],
        p[2],
        1.,
    ]
}
fn slerp(a: Quat, mut b: Quat, t: f64) -> Quat {
    let mut cos = a.iter().zip(b).map(|(&x, y)| x * y).sum::<f64>();
    if cos < 0. {
        cos = -cos;
        b = b.map(|x| -x);
    }
    let angle = cos.clamp(0., 1.).acos();
    let (s, u) = if angle < 1e-5 {
        (1. - t, t)
    } else {
        (
            ((1. - t) * angle).sin() / angle.sin(),
            (t * angle).sin() / angle.sin(),
        )
    };
    let r: Quat = std::array::from_fn(|i| s * a[i] + u * b[i]);
    let n = r.iter().map(|x| x * x).sum::<f64>().sqrt();
    r.map(|v| v / n)
}
fn floats(data: &glb::Data<'_>) -> Result<Vec<f64>> {
    ensure!(data.kind == 5126, "float data");
    let v: Vec<_> = data
        .bytes
        .chunks_exact(4)
        .map(|x| f64::from(float(x)))
        .collect();
    ensure!(v.iter().all(|x| x.is_finite()), "non-finite values");
    Ok(v)
}
struct Track {
    node: usize,
    t: Vec<f64>,
    rot: Vec<Quat>,
}
impl Track {
    fn at(&self, t: f64) -> Quat {
        let hi = self.t.partition_point(|&x| x < t);
        if hi == 0 {
            return self.rot[0];
        }
        if hi == self.t.len() {
            return self.rot[hi - 1];
        }
        let s = (t - self.t[hi - 1]) / (self.t[hi] - self.t[hi - 1]);
        slerp(self.rot[hi - 1], self.rot[hi], s)
    }
}

fn tracks(g: &Glb) -> Result<Vec<Track>> {
    let mut tracks = vec![];
    let clips = array(&g.doc["animations"])?;
    ensure!(clips.len() == 4, "clips");
    for (i, clip) in clips.iter().enumerate() {
        let expected = [
            "Mio_Greeting",
            "Mio_AdjustGlasses",
            "Mio_Welcome",
            "Mio_FingerIsolation",
        ][i];
        ensure!(label(clip)? == expected, "animation name");
        let mut span = 0_f64;
        let mut seen = BTreeSet::new();
        let mut expressions = 0;
        let mut peak = 0_f64;
        for c in array(&clip["channels"])? {
            let target = index(&c["target"]["node"])?;
            let path = c["target"]["path"].as_str().context("path")?;
            ensure!(
                target < array(&g.doc["nodes"])?.len() && seen.insert((target, path)),
                "channel"
            );
            let samp = &clip["samplers"][index(&c["sampler"])?];
            ensure!(
                samp["interpolation"] == "LINEAR",
                "expected linear sampling"
            );
            let t = floats(&g.data(&samp["input"])?)?;
            ensure!(
                t.len() >= 2 && t[0] >= 0. && t.windows(2).all(|w| w[0] < w[1]),
                "key times"
            );
            span = span.max(*t.last().context("duration")?);
            let values = floats(&g.data(&samp["output"])?)?;
            let stride = match path {
                "weights" => 12,
                "rotation" => 4,
                "translation" => 3,
                _ => anyhow::bail!("unknown pose channel"),
            };
            ensure!(values.len() == stride * t.len(), "motion samples");
            if path == "weights" {
                expressions += 1;
                peak = values.iter().copied().fold(peak, f64::max);
            }
            if path == "rotation" {
                ensure!(
                    values
                        .chunks_exact(4)
                        .all(|v| (v.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-4),
                    "quaternion"
                );
            }
            if i == 3 {
                ensure!(path == "rotation" && target < 91, "non-finger animation");
                let rot = values
                    .chunks_exact(4)
                    .map(|v| [v[0], v[1], v[2], v[3]])
                    .collect();
                tracks.push(Track {
                    node: target,
                    t,
                    rot,
                });
            }
        }
        ensure!((span - [6., 5., 5., 8.][i]).abs() < 1e-5, "duration");
        if i < 3 {
            ensure!(expressions == 52 && peak > 0.1, "expression keyframes");
        }
    }
    ensure!(tracks.len() == 30, "finger channel count");
    Ok(tracks)
}
fn skin(g: &Glb, tracks: &[Track], time: f64) -> Result<Vec<Matrix>> {
    let nodes = array(&g.doc["nodes"])?;
    let mut rot = [ID; 91];
    let mut parents = [None; 91];
    for t in tracks {
        rot[t.node] = t.at(time);
    }
    for (i, n) in nodes.iter().enumerate().take(91) {
        ensure!(
            n.get("rotation").is_none() && n.get("scale").is_none() && n.get("matrix").is_none(),
            "unexpected local TRS"
        );
        if let Some(children) = n["children"].as_array() {
            for v in children {
                let child = index(v)?;
                ensure!(
                    child > i && child < 91 && parents[child].replace(i).is_none(),
                    "node parent"
                );
            }
        }
    }
    let mut world = Vec::<Matrix>::new();
    for i in 0..91 {
        let t = nodes[i]
            .get("translation")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()?
            .unwrap_or([0.; 3]);
        let local = matrix(rot[i], t);
        let transform = if i == 0 {
            local
        } else {
            mul(&world[parents[i].context("orphan joint")?], &local)
        };
        world.push(transform);
    }
    let rig = &g.doc["skins"][0];
    let ids = array(&rig["joints"])?;
    let matrices = g.data(&rig["inverseBindMatrices"])?;
    let bytes = matrices.expect(5126, 16)?;
    ensure!(matrices.n == 91 && ids.len() == 91, "joint count");
    let mut palette = vec![];
    let mut seen = BTreeSet::new();
    for (id, m) in ids.iter().zip(bytes.chunks_exact(64)) {
        let ix = index(id)?;
        ensure!(ix < 91 && seen.insert(ix), "joint order");
        let bind: Matrix = std::array::from_fn(|k| f64::from(float(&m[4 * k..])));
        let joint = mul(&world[ix], &bind);
        ensure!(joint.iter().all(|x| x.is_finite()), "invalid transform");
        palette.push(joint);
    }
    Ok(palette)
}
fn names() -> Vec<String> {
    ["R", "L"]
        .into_iter()
        .flat_map(|s| FINGERS.map(|f| format!("{f}_{s}")))
        .collect()
}
fn frames(g: &Glb) -> Result<Vec<Vec<(usize, Matrix)>>> {
    let tracks = tracks(g)?;
    let rest = skin(g, &tracks, 0.)?;
    let mut out = vec![vec![]; 91];
    for (k, name) in names().iter().enumerate() {
        let pose = skin(g, &tracks, 0.4 + 0.8 * k as f64)?;
        let mut active = 0;
        for (j, (x, y)) in pose.iter().zip(&rest).enumerate() {
            let d: Matrix = std::array::from_fn(|i| x[i] - y[i]);
            if d.iter().any(|v| v.abs() > 1e-10) {
                let node = index(&g.doc["skins"][0]["joints"][j])?;
                let bone = label(&g.doc["nodes"][node])?;
                let prefix = name.to_lowercase().replace("little", "pinky");
                let (finger, side) = prefix.split_once('_').context("finger")?;
                ensure!(
                    bone.starts_with(&format!("{finger}_0")) && bone.ends_with(&format!("_{side}")),
                    "unexpected motion {name} {bone}"
                );
                out[j].push((k, d));
                active += 1;
            }
        }
        ensure!(active == 3, "{name} must move three phalanges");
    }
    Ok(out)
}

#[derive(Default)]
struct Stats {
    total: usize,
    vertices: usize,
    shapes: usize,
    moved: [f64; 10],
    leak: [f64; 10],
}
impl Stats {
    fn surface(
        &mut self,
        g: &Glb,
        id: usize,
        name: &str,
        delta: &[Vec<(usize, Matrix)>],
    ) -> Result<()> {
        let p = g.primitive(id)?;
        let a = &p["attributes"];
        let positions = g.data(&a["POSITION"])?;
        let n = positions.n;
        let verts = positions.expect(5126, 3)?;
        let indices = g.data(&p["indices"])?.indices(n)?;
        self.vertices += n;
        self.total += indices.len() / 3;
        if let Some(targets) = p["targets"].as_array() {
            ensure!(
                targets.len() == 12
                    && g.doc["meshes"][id]["extras"]["targetNames"] == json!(SHAPES),
                "missing expression"
            );
            for target in targets {
                let v = g.data(&target["POSITION"])?;
                ensure!(
                    v.kind == 5126 && v.width == 3 && v.n == n,
                    "expression data"
                );
            }
            self.shapes += 1;
        }
        let joints = g.data(&a["JOINTS_0"])?;
        let weights = g.data(&a["WEIGHTS_0"])?;
        ensure!(
            joints.n == n
                && weights.n == n
                && g.doc["accessors"][index(&a["WEIGHTS_0"])?]["normalized"] == true,
            "weight counts"
        );
        let ids = joints.expect(5121, 4)?;
        let ws = weights.expect(5123, 4)?;
        let own = names().iter().position(|s| s == name);
        for ((b, js), w) in verts
            .chunks_exact(12)
            .zip(ids.chunks_exact(4))
            .zip(ws.chunks_exact(8))
        {
            let xyz = point(b);
            ensure!(
                xyz.iter().all(|x| x.abs() < 3.),
                "nonfinite or out-of-bounds vertex"
            );
            let mut sum = 0_u32;
            let mut changed = 0_u16;
            let mut vector = [[0_f64; 3]; 10];
            for k in 0..4 {
                let weight = u16le(&w[2 * k..]);
                sum += u32::from(weight);
                let matrices = delta.get(js[k] as usize).context("skin joint")?;
                if weight == 0 || matrices.is_empty() {
                    continue;
                }
                for &(idx, ref m) in matrices {
                    changed |= 1 << idx;
                    for (axis, v) in vector[idx].iter_mut().enumerate() {
                        let d = m[axis] * f64::from(xyz[0])
                            + m[4 + axis] * f64::from(xyz[1])
                            + m[8 + axis] * f64::from(xyz[2])
                            + m[12 + axis];
                        *v += d * f64::from(weight) / 65535.;
                    }
                }
            }
            ensure!(sum == 65535, "{name} weights");
            while changed != 0 {
                let index = changed.trailing_zeros() as usize;
                let travel = vector[index].iter().map(|x| x * x).sum::<f64>().sqrt() * 1000.;
                let table = if Some(index) == own {
                    &mut self.moved
                } else {
                    &mut self.leak
                };
                table[index] = table[index].max(travel);
                changed &= changed - 1;
            }
        }
        Ok(())
    }
}
pub fn verify(path: &Path) -> Result<Value> {
    let g = Glb::read(path)?;
    ensure!(
        g.doc["asset"]["extras"]["sourceSha256"] == ORIGINAL
            && array(&g.doc["skins"])?.len() == 1
            && array(&g.doc["meshes"])?.len() == 125
            && array(&g.doc["nodes"])?.len() == 216,
        "unexpected released body"
    );
    let delta = frames(&g)?;
    let mut stats = Stats::default();
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for node in array(&g.doc["nodes"])?
        .iter()
        .filter(|n| !n["mesh"].is_null())
    {
        let ix = index(&node["mesh"])?;
        let name = label(node)?;
        ensure!(
            node["skin"] == 0 && ids.insert(ix) && seen.insert(name),
            "one skinned object per mesh"
        );
        stats.surface(&g, ix, name, &delta)?;
    }
    ensure!(
        ids.len() == 125
            && stats.shapes == 52
            && ["Wrist_R", "Wrist_L", "Palm_L", "Palm_R"]
                .iter()
                .all(|s| seen.contains(s)),
        "missing surfaces"
    );
    let mut isolated = json!({});
    for (k, name) in names().iter().enumerate() {
        let (mm, other) = (stats.moved[k], stats.leak[k]);
        ensure!(
            mm > 9. && other < 0.001,
            "{name} travel={mm} leaked={other} mm"
        );
        isolated[name] = json!({"travel_mm":mm,"max_other_mm":other});
    }
    Ok(
        json!({"isolated":isolated,"vertices":stats.vertices,"triangles":stats.total,"bones":91,"meshes":ids.len(),"face_parts":stats.shapes,
        "clips":4,"expression_names":SHAPES,"finger_bones":30,"source_sha256":ORIGINAL}),
    )
}
