//! Narrow GLB 2.0 reader/writer for the local sculpt. All buffers and images
//! must be embedded. We never follow URI, extension or script references.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
pub type Point = [f32; 3];
pub struct Glb {
    pub doc: Value,
    pub bin: Vec<u8>,
}
pub fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).context("array")
}
pub fn index(v: &Value) -> Result<usize> {
    usize::try_from(v.as_u64().context("index")?).context("index range")
}
pub fn label(v: &Value) -> Result<&str> {
    v["name"].as_str().context("name")
}
pub fn push(v: &mut Value, x: Value) -> Result<usize> {
    let arr = v.as_array_mut().context("append to array")?;
    let ix = arr.len();
    arr.push(x);
    Ok(ix)
}
pub fn float(b: &[u8]) -> f32 {
    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
pub fn point(b: &[u8]) -> Point {
    [float(b), float(&b[4..]), float(&b[8..])]
}
pub fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
pub fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub struct Data<'a> {
    pub bytes: &'a [u8],
    pub n: usize,
    pub kind: usize,
    pub width: usize,
}
impl Data<'_> {
    pub fn expect(&self, kind: usize, width: usize) -> Result<&[u8]> {
        ensure!(
            self.kind == kind && self.width == width,
            "unexpected accessor type"
        );
        Ok(self.bytes)
    }
    pub fn points(&self) -> Result<Vec<Point>> {
        Ok(self.expect(5126, 3)?.chunks_exact(12).map(point).collect())
    }
    pub fn indices(&self, vertices: usize) -> Result<Vec<u32>> {
        ensure!(self.width == 1 && self.n.is_multiple_of(3), "triangles");
        let ids: Vec<_> = match self.kind {
            5123 => self
                .bytes
                .chunks_exact(2)
                .map(|b| u32::from(u16le(b)))
                .collect(),
            5125 => self.bytes.chunks_exact(4).map(u32le).collect(),
            _ => bail!("index format"),
        };
        ensure!(ids.iter().all(|i| (*i as usize) < vertices), "vertex index");
        Ok(ids)
    }
}
impl Glb {
    pub fn read(path: &Path) -> Result<Self> {
        Self::parse(fs::File::open(path).with_context(|| format!("開けません {}", path.display()))?)
    }
    pub fn parse(mut f: impl Read) -> Result<Self> {
        let mut header = [0; 20];
        f.read_exact(&mut header)?;
        let len = u32le(&header[8..]) as usize;
        let n = u32le(&header[12..]) as usize;
        ensure!(
            &header[..4] == b"glTF"
                && u32le(&header[4..]) == 2
                && &header[16..] == b"JSON"
                && n <= 4_194_304
                && n.is_multiple_of(4)
                && len <= 300_000_000,
            "invalid GLB header"
        );
        let mut meta = vec![0; n];
        f.read_exact(&mut meta)?;
        let doc = crate::envelope::loads(&meta)?;
        let mut chunk = [0; 8];
        f.read_exact(&mut chunk)?;
        let m = u32le(&chunk) as usize;
        ensure!(
            &chunk[4..] == b"BIN\0"
                && 28 + n + m == len
                && m.is_multiple_of(4)
                && doc["asset"]["version"] == "2.0"
                && array(&doc["buffers"])?.len() == 1
                && doc["buffers"][0].get("uri").is_none()
                && doc["images"]
                    .as_array()
                    .is_none_or(|images| images.iter().all(|im| im.get("uri").is_none()))
                && index(&doc["buffers"][0]["byteLength"])?
                    .checked_add(3)
                    .map(|x| x & !3)
                    == Some(m),
            "invalid embedded buffer"
        );
        let mut bin = vec![0; m];
        f.read_exact(&mut bin)?;
        ensure!(f.read(&mut [0])? == 0, "trailing data");
        let result = Self { doc, bin };
        for ix in 0..array(&result.doc["accessors"])?.len() {
            result.access(ix)?;
        }
        Ok(result)
    }
    pub fn access(&self, ix: usize) -> Result<Data<'_>> {
        let a = &self.doc["accessors"][ix];
        let kind = index(&a["componentType"])?;
        let size = match kind {
            5121 => 1,
            5123 => 2,
            5125 | 5126 => 4,
            _ => bail!("component type"),
        };
        let width = match a["type"].as_str() {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            Some("MAT4") => 16,
            _ => bail!("width"),
        };
        let v = &self.doc["bufferViews"][index(&a["bufferView"])?];
        let offset = v["byteOffset"].as_u64().unwrap_or_default() as usize;
        let n = index(&a["count"])?;
        let step = size * width;
        let bytes = n.checked_mul(step).context("count")?;
        ensure!(
            n > 0
                && v["buffer"] == 0
                && v["byteStride"].as_u64().unwrap_or(step as u64) == step as u64
                && a["byteOffset"].as_u64().unwrap_or_default() == 0
                && a.get("sparse").is_none()
                && index(&v["byteLength"])? == bytes
                && offset.is_multiple_of(size),
            "accessor {ix} layout"
        );
        let slice = self
            .bin
            .get(offset..offset.checked_add(bytes).context("offset")?)
            .context("accessor bounds")?;
        Ok(Data {
            bytes: slice,
            n,
            kind,
            width,
        })
    }
    pub fn data(&self, id: &Value) -> Result<Data<'_>> {
        self.access(index(id)?)
    }
    pub fn primitive(&self, i: usize) -> Result<&Value> {
        let p = array(&self.doc["meshes"][i]["primitives"])?;
        ensure!(
            p.len() == 1 && (p[0]["mode"].is_null() || p[0]["mode"] == 4),
            "single triangle primitive"
        );
        Ok(&p[0])
    }
    pub fn new() -> Self {
        Self {
            doc: json!({"asset":{"version":"2.0","generator":"Mio / sculpt tools"},"scene":0,
            "scenes":[{"nodes":[0]}],"nodes":[{"name":"Mio","children":[]}],"meshes":[],"materials":[],"accessors":[],"bufferViews":[]}),
            bin: vec![],
        }
    }
    pub fn accessor(
        &mut self,
        bytes: &[u8],
        kind: usize,
        dim: &str,
        n: usize,
        normalized: bool,
    ) -> Result<usize> {
        let view = push(
            &mut self.doc["bufferViews"],
            json!({"buffer":0,"byteOffset":self.bin.len(),"byteLength":bytes.len(),
            "target":if dim=="SCALAR"{34963}else{34962}}),
        )?;
        self.bin.extend_from_slice(bytes);
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let mut a = json!({"bufferView":view,"componentType":kind,"count":n,"type":dim});
        if normalized {
            a["normalized"] = true.into();
        }
        let ix = push(&mut self.doc["accessors"], a)?;
        self.access(ix)?;
        Ok(ix)
    }
    pub fn mesh(
        &mut self,
        name: &str,
        positions: &[Point],
        normals: &[Point],
        ids: &[u32],
        material: usize,
        mut attrs: Value,
    ) -> Result<usize> {
        let n = positions.len();
        ensure!(
            n > 0
                && n == normals.len()
                && ids.len().is_multiple_of(3)
                && ids.iter().all(|&i| (i as usize) < n),
            "mesh cardinality"
        );
        let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
        let mut buf = Vec::with_capacity(n * 12);
        for p in positions {
            for i in 0..3 {
                let x = p[i];
                ensure!(x.is_finite(), "position");
                low[i] = low[i].min(x);
                high[i] = high[i].max(x);
                buf.extend_from_slice(&x.to_le_bytes());
            }
        }
        let pos = self.accessor(&buf, 5126, "VEC3", n, false)?;
        self.doc["accessors"][pos]["min"] = json!(low.map(f64::from));
        self.doc["accessors"][pos]["max"] = json!(high.map(f64::from));
        attrs["POSITION"] = json!(pos);
        buf.clear();
        for &x in normals.iter().flatten() {
            ensure!(x.is_finite(), "normal");
            buf.extend_from_slice(&x.to_le_bytes());
        }
        attrs["NORMAL"] = json!(self.accessor(&buf, 5126, "VEC3", n, false)?);
        buf.clear();
        if n < 65536 {
            for &i in ids {
                buf.extend_from_slice(&(i as u16).to_le_bytes());
            }
        } else {
            for &i in ids {
                buf.extend_from_slice(&i.to_le_bytes());
            }
        }
        let indices = self.accessor(
            &buf,
            if n < 65536 { 5123 } else { 5125 },
            "SCALAR",
            ids.len(),
            false,
        )?;
        push(
            &mut self.doc["meshes"],
            json!({"name":name,"primitives":[{"attributes":attrs,"indices":indices,"material":material}]}),
        )
    }
    pub fn write(&mut self, mut dest: impl Write) -> Result<()> {
        self.doc["buffers"] = json!([{"byteLength":self.bin.len()}]);
        let mut meta = serde_json::to_vec(&self.doc)?;
        meta.resize(meta.len().next_multiple_of(4), b' ');
        dest.write_all(b"glTF\x02\0\0\0")?;
        dest.write_all(&u32::try_from(28 + meta.len() + self.bin.len())?.to_le_bytes())?;
        dest.write_all(&(meta.len() as u32).to_le_bytes())?;
        dest.write_all(b"JSON")?;
        dest.write_all(&meta)?;
        dest.write_all(&(self.bin.len() as u32).to_le_bytes())?;
        dest.write_all(b"BIN\0")?;
        dest.write_all(&self.bin)?;
        Ok(())
    }
}
