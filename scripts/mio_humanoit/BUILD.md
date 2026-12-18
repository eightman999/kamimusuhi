# 澪の制作データと復元

`Mio-Masters.zip` は彩色、ウェイト、表情を調整した3つの制作ファイルです。アップロードされた原型を含む派生データなので、手元で保管してください。利用者向けの `Mio-3D.zip` に入っている `Mio.blend` は、Blenderでポーズや形状を編集するときの出発点です。操作方法は `scripts/mio_humanoit/VIEWER.md` にあります。

## 復元

このプロジェクトのルートから実行します。Rust 1.92以降とXcode Command Line Toolsを使います。アバターのコマンドは言語モデル、個体データ、推論サーバーを使いません。最初にRust依存が必要な場合は `scripts/mio-avatar --help` を実行します。

```bash
master=artifacts/mio-humanoit/Mio-Masters.zip
work=$(mktemp -d)
unzip -q "$master" -d "$work"
(cd "$work" && shasum -a 256 -c SHA256SUMS)
out="$work/rebuilt"
scripts/mio-avatar --avatar-assemble --home "$work" --avatar-out "$out"
scripts/mio-avatar --avatar-check --avatar-out "$out"
scripts/mio-avatar --avatar-viewer --home "$work" --avatar-out "$out"
scripts/mio-avatar --viewer-check --avatar-out "$out"
printf '復元先 %s\n' "$out"
```

- `mio-build/statue/rig-490000.glb` に通常版の体、髪、衣服、指の造形とスキニングを保存しています。`rig-0.glb` は高密度版です。指が袖や髪等に接していた5箇所を修復し、両手とも手首・手のひら・親指から小指の7面群に分けてあります。
- `features.glb` は顔の可動部、眼鏡、表情、91ボーンの基準姿勢と4つの動作です。Rustはジョイントを名前と順番で照合し、全身を1.66 mのモデルに合わせ、正規化済みの各頂点のウェイトを保持します。
- `--avatar-check` は2ファイル内のアニメーション、逆バインド行列、ウェイトから各頂点の変位を計算します。指の独立動作は `Mio_FingerIsolation` の10区間の中央を評価します。同じテストは別の衣装や任意の新しい動きには適用していません。
- `scripts/mio_humanoit/build.sh --tools` で生成したローカルの読込検査器があれば、`scripts/mio-avatar --avatar-motion --avatar-out "$out"` で両GLBをHumanoitとThree.jsに読み込ませられます。Chromeの一時プロファイルで通信を無効にして、4動作と表情、手の変位を検査します。
- `--avatar-viewer` はブラウザ用の3D表示をHTMLに内蔵します。`deploy/resident/dashboard/assets/mio/sculpt.gz` がなければ、指定した制作データの通常版から復元します。既存ファイルのSHA-256が違う場合は保持して終了します。`--viewer-check` にはMacのChromeが必要です。

## 提供された原型の分割

```bash
out=$(mktemp -d)
scripts/mio-avatar --avatar-parts \
  --avatar-source "$HOME/Downloads/anime girl 3d model.glb" --avatar-out "$out"
```

この処理はオリジナルの31面群から、4,993,714三角形をすべて残した41パーツの `Mio-Parts.glb` と `parts.json` を作ります。左右の手だけ接続関係と指の軸を調べ、付け根を回転の原点にします。入力のSHA-256は `119ed7bee3a878a233d4a510504abda241fe812b66811804fae0d90544326ca1` に固定しています。原型の手を保った無彩色版です。可動版の造形や色、ウェイトは制作データに保存してあり、別の原型から自動で学習・生成する機能はありません。

## 表示と配布物

表示側を編集したときは `scripts/mio_humanoit/build.sh` でHumanoitとThree.jsをブラウザ用にまとめ、`scripts/mio-avatar --dashboard-check http://127.0.0.1:7860/` で実際の会話画面を検査します。表示のビルドに限りBunとNodeを使います。初回は固定した2つのアーカイブをダウンロードして照合します。3Dの処理、GLB入出力、検証、HTMLの組み立て、ZIPの作成手順はRustにあります。

`--avatar-masters` は元の3つの制作GLBとSHA-256一覧、本文書、素材の表記をまとめます。`--avatar-zip` は `--avatar-out` の中に揃えた完成品と、リポジトリ内の操作説明・素材表記の計17ファイルをまとめ、名前とCRCを検査します。Blenderの編集用シーン、レンダー、映像は既存の制作物で、組み立てのたびに再生成しません。出力に別の内容が存在する場合は新しいディレクトリを指定してください。

ライセンスと参照元は `LICENSES.md` を確認してください。
