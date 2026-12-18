//! Freeze the studio's flat public file list when the resident is built.
//! No paths supplied by HTTP clients are ever opened on disk.
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const STUDIO: &str = "../../deploy/resident/dashboard/assets/mio";

fn media_type(name: &str) -> Option<&'static str> {
    let (stem, ext) = name.split_once('.')?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    match ext {
        "html" => Some("text/html; charset=utf-8"),
        "js" => Some("text/javascript; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        "webp" => Some("image/webp"),
        "gz" if stem == "sculpt" => Some("application/gzip"),
        _ => None,
    }
}

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed={STUDIO}");
    let mut assets = Vec::new();
    // The generated studio may be absent before its first export.
    if Path::new(STUDIO).try_exists()? && fs::symlink_metadata(STUDIO)?.is_dir() {
        for entry in fs::read_dir(STUDIO)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Ok(name) = entry.file_name().into_string()
                && let Some(mime) = media_type(&name)
            {
                assets.push((name, mime));
            }
        }
    }
    assets.sort_unstable();

    let out = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    let mut file = fs::File::create(Path::new(&out).join("mio_assets.rs"))?;
    writeln!(file, "&[")?;
    for (name, mime) in assets {
        writeln!(
            file,
            r#"("/assets/mio/{name}", "{mime}", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/{STUDIO}/{name}"))),"#
        )?;
    }
    writeln!(file, "]")
}
