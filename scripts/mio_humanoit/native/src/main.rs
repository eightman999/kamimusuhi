//! Standalone local tools for the Mio 3D rig.
mod avatar;
mod browser;
mod envelope;
mod ui;

include!("digest.rs");
use anyhow::{Context, Result, bail, ensure};
use std::path::PathBuf;

mod assets {
    use anyhow::Result;
    use sha2::{Digest, Sha256};
    use std::{fs::File, path::Path};

    pub fn hash(path: &Path) -> Result<String> {
        let mut hash = Sha256::new();
        use std::io::Read;
        let mut file = File::open(path)?;
        let mut buf = vec![0; 128 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        Ok(crate::hex(&hash.finalize()))
    }
}

struct Opt {
    mode: String,
    home: PathBuf,
    target: PathBuf,
    out: PathBuf,
}

const HELP: &str = "scripts/mio-avatar ACTION [--home DIR] [--avatar-out DIR]
  --avatar-parts --avatar-source FILE   指と手を独立したパーツに分割
  --avatar-assemble                      制作データから2種類のGLBを組み立てる
  --avatar-check                         全頂点で指の独立性を検査
  --avatar-runtime                       ローカルの原型を表示用に圧縮
  --avatar-viewer                        オフラインのMio.htmlを作成
  --avatar-masters / --avatar-zip        制作データまたは配布用データの梱包
  --avatar-motion                        4つの動作を3D読込処理で検証
  --viewer-check                         オフラインの画面と手指の操作を確認
  --dashboard-check http://127.0.0.1:PORT/   一時テストノードの3D表示を確認";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    if matches!(mode.as_str(), "" | "-h" | "--help") {
        println!("{HELP}");
        return Ok(());
    }
    if mode == "--dashboard-check" {
        let url = args.next().context("missing local test URL")?;
        ensure!(args.next().is_none(), "unexpected argument");
        println!("{}", ui::dashboard(&url)?);
        return Ok(());
    }
    ensure!(
        matches!(
            mode.as_str(),
            "--avatar-parts"
                | "--avatar-assemble"
                | "--avatar-check"
                | "--avatar-runtime"
                | "--avatar-viewer"
                | "--avatar-masters"
                | "--avatar-zip"
                | "--avatar-motion"
                | "--viewer-check"
        ),
        "unknown action\n{HELP}"
    );
    let mut opt = Opt {
        mode,
        home: ".local/mio".into(),
        target: PathBuf::new(),
        out: "artifacts/mio-humanoit".into(),
    };
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
            .context("missing path")?;
        match flag.as_str() {
            "--home" => opt.home = value.into(),
            "--avatar-source" if opt.mode == "--avatar-parts" => opt.target = value.into(),
            "--avatar-out" => opt.out = value.into(),
            _ => bail!("unknown argument {flag}"),
        }
    }
    let report = if opt.mode == "--viewer-check" {
        ui::viewer(&opt.out)?
    } else {
        avatar::run(&opt)?
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_ambiguous_metadata() {
        assert!(super::envelope::loads(br#"{"mesh":1,"mesh":2}"#).is_err());
        assert!(super::envelope::loads(br#"{"mesh":1}"#).is_ok());
    }
    #[test]
    fn hashes_files_in_order() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"mio").unwrap();
        assert_eq!(
            super::assets::hash(file.path()).unwrap(),
            super::digest(b"mio")
        );
    }
}
