//! Face partition of the supplied sculpt. Weld boundary indices only for
//! traversing the hand. Emit exact original faces, normals and seam copies.
use super::{
    FINGERS, ORIGINAL, PARTS,
    glb::{Glb, Point, array, index, push},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};
type V = [f64; 3];
type PathLine = [V; 4];
// In thousandths of the height, with R defined from Mio's point of view.
// These are the actual traced ridges, including the contacts at the thumbs.
const WRISTS: [V; 2] = [[-94., 740., 122.7], [24., 615., 162.]];
const AXES: [[PathLine; 5]; 2] = [
    [
        [
            [-76., 754., 110.],
            [-68., 765., 108.],
            [-61., 776., 109.],
            [-57., 790., 111.],
        ],
        [
            [-69., 773., 118.],
            [-54., 784., 121.],
            [-41., 784., 119.],
            [-31., 789., 118.5],
        ],
        [
            [-64., 772., 127.],
            [-45., 776., 126.],
            [-32., 772., 122.],
            [-20.4, 773., 120.],
        ],
        [
            [-63., 767., 135.],
            [-45., 770., 134.],
            [-33., 765., 130.],
            [-22., 765., 128.],
        ],
        [
            [-64., 758., 142.],
            [-47., 760., 142.],
            [-39., 755., 138.],
            [-30., 754., 137.],
        ],
    ],
    [
        [
            [7., 613., 153.],
            [-12., 614., 154.],
            [-31., 613., 155.],
            [-44., 617., 154.],
        ],
        [
            [-11., 625., 165.],
            [-30., 618., 169.],
            [-40., 606., 164.],
            [-48.5, 599., 161.],
        ],
        [
            [-10., 624., 176.],
            [-26., 612., 176.],
            [-36., 600., 170.],
            [-45.4, 589., 166.],
        ],
        [
            [-6., 617., 183.],
            [-22., 606., 182.],
            [-32., 596., 177.],
            [-41., 587.5, 171.],
        ],
        [
            [-2., 611., 187.],
            [-15., 600., 188.],
            [-24., 592., 183.],
            [-30.5, 589., 181.],
        ],
    ],
];
fn delta(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn score(p: V, i: usize, axis: &PathLine) -> f64 {
    let mut best = f64::INFINITY;
    let mut along = 0.;
    for (j, w) in axis.windows(2).enumerate() {
        let target = delta(p, w[0]);
        let segment = delta(w[1], w[0]);
        let q = dot(target, segment) / dot(segment, segment);
        let diff = delta(target, segment.map(|x| x * q.clamp(0., 1.)));
        let distance = dot(diff, diff);
        if distance < best {
            best = distance;
            along = j as f64 + q.clamp(if j == 0 { -2. } else { 0. }, if j == 2 { 2. } else { 1. });
        }
    }
    best.sqrt() + ([0.05, 0.01, 0.025, 0.03, 0.035][i] - along).max(0.) * 65.
        - if i == 0 { 0.45 } else { 0. }
}
fn region(p: V, side: usize) -> u8 {
    let [x, y, _] = p;
    if (side == 0 && y < 738. + 0.23 * (x + 96.)) || (side == 1 && x > 23. + 0.135 * (y - 615.)) {
        return 6;
    }
    let mut result = 0;
    let mut best = f64::INFINITY;
    for (i, axis) in AXES[side].iter().enumerate() {
        let value = score(p, i, axis);
        if value < best {
            best = value;
            result = if value < if i == 0 { 10.5 } else { 9.5 } {
                1 + i as u8
            } else {
                0
            };
        }
    }
    result
}
fn edge(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}
fn root(mut v: u32, reps: &[u32]) -> u32 {
    while reps[v as usize] != v {
        v = reps[v as usize];
    }
    v
}
fn topology(p: &[Point], faces: &[u32]) -> Result<Vec<Vec<usize>>> {
    let mut open = HashMap::<_, i32>::new();
    for f in faces.chunks_exact(3) {
        for i in 0..3 {
            let (a, b) = (f[i], f[(i + 1) % 3]);
            *open.entry(edge(a, b)).or_default() += if a < b { 1 } else { -1 };
        }
    }
    let mut boundary = vec![false; p.len()];
    for ((a, b), v) in open {
        if v != 0 {
            boundary[a as usize] = true;
            boundary[b as usize] = true;
        }
    }
    let mut reps: Vec<_> = (0..p.len() as u32).collect();
    let mut seen: HashMap<[i32; 3], Vec<u32>> = HashMap::new();
    for (i, &x) in p.iter().enumerate().filter(|(i, _)| boundary[*i]) {
        let [a, b, c] = x.map(|v| (f64::from(v) / 0.000015).floor() as i32);
        for u in a - 1..=a + 1 {
            for v in b - 1..=b + 1 {
                for w in c - 1..=c + 1 {
                    if let Some(others) = seen.get(&[u, v, w]) {
                        for &j in others {
                            let d = delta(x.map(f64::from), p[j as usize].map(f64::from));
                            if dot(d, d) <= 0.000015_f64.powi(2) {
                                let (a, b) = (root(i as u32, &reps), root(j, &reps));
                                reps[a.max(b) as usize] = a.min(b);
                            }
                        }
                    }
                }
            }
        }
        seen.entry([a, b, c]).or_default().push(i as u32);
    }
    let mut links = vec![vec![]; faces.len() / 3];
    let mut table: HashMap<(u32, u32), usize> = HashMap::new();
    for (i, f) in faces.chunks_exact(3).enumerate() {
        for k in 0..3 {
            let e = edge(root(f[k], &reps), root(f[(k + 1) % 3], &reps));
            ensure!(e.0 != e.1, "degenerate hand edge");
            if let Some(j) = table.insert(e, i) {
                links[i].push(j);
                links[j].push(i);
            }
        }
    }
    Ok(links)
}
fn islands(labels: &[u8], adj: &[Vec<usize>]) -> Vec<usize> {
    let mut major: [Vec<usize>; 7] = Default::default();
    let mut seen = vec![false; labels.len()];
    let mut stray = vec![];
    for (i, &label) in labels.iter().enumerate() {
        if seen[i] {
            continue;
        }
        let mut group = vec![i];
        seen[i] = true;
        let mut j = 0;
        while j < group.len() {
            for &k in &adj[group[j]] {
                if !seen[k] && labels[k] == label {
                    seen[k] = true;
                    group.push(k);
                }
            }
            j += 1;
        }
        let current = &mut major[label as usize];
        if group.len() > current.len() {
            std::mem::swap(current, &mut group);
        }
        stray.append(&mut group);
    }
    stray
}
fn assign(s: &Surface, side: usize) -> Result<Vec<u8>> {
    let adj = topology(&s.p, &s.ids)?;
    let mut labels: Vec<_> = s
        .ids
        .chunks_exact(3)
        .map(|f| {
            let mut centre = [0.; 3];
            for &i in f {
                for (v, c) in s.p[i as usize].iter().zip(&mut centre) {
                    *c += f64::from(*v) * 1000. / 3.;
                }
            }
            region(centre, side)
        })
        .collect();
    for _ in 0..4 {
        let stray = islands(&labels, &adj);
        if stray.is_empty() {
            break;
        }
        for &i in &stray {
            labels[i] = 7;
        }
        for _ in 0..60 {
            let mut pending = vec![];
            for &i in &stray {
                if labels[i] != 7 {
                    continue;
                }
                let mut votes = [0; 8];
                for &j in &adj[i] {
                    votes[labels[j] as usize] += 1;
                }
                let k = (0..7).rev().max_by_key(|&j| votes[j]).context("vote")?;
                if votes[k] > 0 {
                    pending.push((i, k as u8));
                }
            }
            if pending.is_empty() {
                break;
            }
            for (i, k) in pending {
                labels[i] = k;
            }
        }
        ensure!(!labels.contains(&7), "disconnected hand");
    }
    ensure!(islands(&labels, &adj).is_empty(), "isolated finger island");
    Ok(labels)
}
#[derive(Default)]
struct Surface {
    p: Vec<Point>,
    normals: Vec<Point>,
    ids: Vec<u32>,
}
impl Surface {
    fn extend(&mut self, g: &Glb, i: usize) -> Result<()> {
        let p = g.primitive(i)?;
        let attr = &p["attributes"];
        let points = g.data(&attr["POSITION"])?.points()?;
        let n = self.p.len() as u32;
        let ids = g.data(&p["indices"])?.indices(points.len())?;
        self.ids.extend(ids.into_iter().map(|k| k + n));
        self.normals.extend(g.data(&attr["NORMAL"])?.points()?);
        self.p.extend(points);
        ensure!(self.normals.len() == self.p.len(), "normal count");
        Ok(())
    }
    fn emit(
        &self,
        out: &mut Glb,
        name: &str,
        ids: &[u32],
        parent: usize,
        local: Option<(V, V)>,
    ) -> Result<f64> {
        let mut map = vec![u32::MAX; self.p.len()];
        for &id in ids {
            map[id as usize] = 0;
        }
        let (mut p, mut normals) = (vec![], vec![]);
        let mut max = 0_f64;
        for (i, reuse) in map.iter_mut().enumerate() {
            if *reuse == u32::MAX {
                continue;
            }
            *reuse = p.len() as u32;
            let mut pt = self.p[i];
            if let Some((origin, _)) = local {
                for (v, offset) in pt.iter_mut().zip(origin) {
                    let src = f64::from(*v);
                    *v = (src - offset) as f32;
                    max = max.max((f64::from(*v) + offset - src).abs());
                }
            }
            p.push(pt);
            normals.push(self.normals[i]);
        }
        ensure!(max < 7e-8, "source drift {max}");
        let remapped: Vec<_> = ids.iter().map(|i| map[*i as usize]).collect();
        let mesh = out.mesh(name, &p, &normals, &remapped, 0, json!({}))?;
        let mut node = json!({"name":name,"mesh":mesh});
        if let Some((origin, offset)) = local {
            node["translation"] = json!(delta(origin, offset));
        }
        let idx = push(&mut out.doc["nodes"], node)?;
        push(&mut out.doc["nodes"][parent]["children"], json!(idx))?;
        Ok(max)
    }
}

pub fn split(input: &Path, dir: &Path) -> Result<Value> {
    ensure!(
        crate::assets::hash(input)? == ORIGINAL,
        "指定の原型と SHA-256 が異なります。別の造形に固定の手指位置は適用できません"
    );
    let src = Glb::read(input)?;
    ensure!(
        array(&src.doc["meshes"])?.len() == PARTS.len(),
        "source layout"
    );
    let mut out = Glb::new();
    out.doc["materials"] = json!([{"name":"Porcelain","pbrMetallicRoughness":{
        "baseColorFactor":[0.89,0.86,0.85,1.0],"metallicFactor":0,"roughnessFactor":0.74}}]);
    let mut counts = json!({});
    let mut drift = 0_f64;
    for (i, &name) in PARTS.iter().enumerate() {
        if [15, 16, 24, 26].contains(&i) {
            continue;
        }
        let mut s = Surface::default();
        s.extend(&src, i)?;
        s.emit(&mut out, name, &s.ids, 0, None)?;
        counts[name] = json!(s.ids.len() / 3);
    }
    for (side, (letter, blocks)) in [("R", [15, 24]), ("L", [16, 26])].into_iter().enumerate() {
        let mut s = Surface::default();
        for b in blocks {
            s.extend(&src, b)?;
        }
        let labels = assign(&s, side)?;
        let wrist = WRISTS[side].map(|x| x / 1000.);
        let hand = push(
            &mut out.doc["nodes"],
            json!({"name":format!("Hand_{letter}"),"translation":wrist,"children":[]}),
        )?;
        push(&mut out.doc["nodes"][0]["children"], json!(hand))?;
        for (i, part) in std::iter::once("Palm")
            .chain(FINGERS)
            .chain(["Wrist"])
            .enumerate()
        {
            let name = format!("{part}_{letter}");
            let pivot = if (1..=5).contains(&i) {
                AXES[side][i - 1][0].map(|x| x / 1000.)
            } else {
                wrist
            };
            let mut ids = vec![];
            for (&k, triangle) in labels.iter().zip(s.ids.chunks_exact(3)) {
                if k as usize == i {
                    ids.extend_from_slice(triangle);
                }
            }
            ensure!(ids.len() > 360, "empty hand segment");
            drift = drift.max(s.emit(&mut out, &name, &ids, hand, Some((pivot, wrist)))?);
            counts[name] = json!(ids.len() / 3);
        }
    }
    let n = counts
        .as_object()
        .context("part sizes")?
        .values()
        .map(index)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .sum::<usize>();
    ensure!(
        n == 4_993_714 && array(&out.doc["meshes"])?.len() == 41,
        "face count"
    );
    let file = dir.join("Mio-Parts.glb");
    out.write(std::fs::File::create_new(file)?)?;
    let report = json!({"source_sha256":ORIGINAL,"source_triangles":n,"parts":counts,"max_local_roundtrip_error":drift});
    std::fs::write(
        dir.join("parts.json"),
        serde_json::to_string_pretty(&report)? + "\n",
    )?;
    Ok(report)
}
