# 澪の組み立てモデル

[操作ガイド](USAGE.md) の配布用リンクは、展開後の `Mio/` フォルダを基準にしています。ローカルの出力先は `artifacts/mio-rig/`、完成一式は同フォルダの `Mio-Rig.zip` です。閲覧と編集は `index.html` から始められます。動画と PSD を含め、ネット接続なしで使えます。

## 制作データ

- 入力は `mio_parts_set.zip`。今回使用したファイルの SHA-256 は `b33d80d8b81ca2c74ff348ca50417ff9c363fcfd2a2ae45d1d4069a1e359d9f0`。元 ZIP は読み取り専用で扱います。
- `catalog.py` は PSD の25グループを読み、対応する PNG 123枚はバイト列を維持します。グループ06・07に限り、PSD 内の12層から透明余白を除いて PNG に変換します。変換前のオフセットと切り取り範囲は `source/catalog.json` に記録します。`bindings.py` は原画から、動画用に再構成したモデルの試着設定への対応表です。
- [待機動画](../mio_parallax/README.md) の立ち絵、閉眼、湖、光輪を基準に、添付の目、口、装飾、脚、小道具等を位置合わせしています。眼鏡やヘアピンの一部にはダッシュボードの既存素材 `assets/layers/` を使います。顔、髪、胴体、衣類や手の隠れていた部分などには補完用の画像を使います。生成した13点と入力文は [art/](art/) と [art/prompts.json](art/prompts.json) にあります。`rest_reference.png` は基本姿勢の位置合わせ用です。再生成に外部画像生成 API は使いません。
- `build.py` が各部位のモジュールを呼び出し、`artwork.py` の基準画面に整列します。拡張前の動画用立ち絵の左上が (417, 80)、全体で 1920 × 2560 px。パーツは個別の最小矩形として保存し、`rig.json` の位置で重ねます。衣装、表情、左右の腕などの選択肢は `options.py` にあります。
- `arms.py` と `body.py` はポーズごとに肩を袖ぐりへ合わせます。上腕とゴシックの袖山は「肩・上腕の付け根」グループで上着の奥に収め、手と前腕は手前に出します。オフショルダーは3サイズに対し、左右の袖帯を4形状ずつ、計24層に分けて7ポーズに対応させています。基本姿勢の右手に隠れる上腕は反対側の上腕から復元しています。
- 顔は `artwork.py` の左右の目の支点を共有します。`face.py` が両目を結ぶ線に直交する軸に鼻と12口形を揃え、眉・まぶた・白目・瞳を同じ座標変換で配置します。`hair.py` は前髪の毛先を目の傾きに合わせ、`ornaments.py` はブリッジの幅とレンズの位置を調整します。`actor.js` は視線移動後の虹彩と反射を白目の範囲に収めます。
- `sleeves.py` は肩から肘への軸に沿って上腕の内外の輪郭を測り、白い半袖のふくらみと袖口を合わせます。肌の後ろに裏地、手前に肌のアルファで切った落ち影と前布を置きます。上着がオフショルダーで追加袖がない状態に連動するため、保存済みの組み合わせを変更せずに使えます。夏衣・制服・ストリートの袖口は元絵の楕円の内側を分けています。生成素材 [off_sleeve.png](art/off_sleeve.png) の参照は標準サイズの上着です。
- `tailoring.py` は鎖骨と上腕の肌を比較し、光沢と線画を保ちながら標準肌の明るさと色味を合わせてから4肌色に展開します。振袖の手首は原画の手首飾りと布の間から分け、前腕の関節に登録します。袖口は振袖の縁取りと裏地、ゴシックのフリルの裏地に分かれます。夏衣・制服・ストリートでは上腕の両側を測り、布の前後を同じ量だけ移動します。
- `atlas.py` は実寸のまま各スプライトを可逆 WebP に配置し、各ページをデコードして RGBA を照合します。選択ボタンの見本だけ別の縮小画像を使います。ブラウザ本体は `deploy/resident/dashboard/assets/mio/` の `actor.js`、`studio.*`、`psd.js`。ファイル単独で動くスタジオには試着データと画像交換用の `materials.js` も組み込みます。
- `actor.js` は支点ごとのアフィン変換を親から子へ合成します。グループ単位の変形に加えて、個別の毛束、耳、房、目の反射、指先、裾、結晶を動かします。メッシュを使う Cubism プロジェクトへの変換は行いません。

## 再構築

Python 3.12 用の依存は [requirements.txt](requirements.txt) を参照してください。動画には ffmpeg の libx264、ブラウザの検証と収録にはローカルの Chrome が必要です。以下はリポジトリのルートから、仮想環境を有効にして実行します。出力先の同名ファイルを再生成するため、手で修正した PNG や設定は別の場所に保存しておきます。

```sh
work=artifacts/mio-rig
zipfile="$HOME/Downloads/mio_parts_set.zip"
python scripts/mio_parallax/prepare.py "$zipfile"
python scripts/mio_rig/catalog.py "$zipfile"
python scripts/mio_rig/build.py --review
python scripts/mio_rig/export_psd.py "$work/rig.json" "$work/output/Mio.psd"
python scripts/mio_rig/export_psd.py "$work/rig.json" "$work/output/Mio-base.psd" --visible-only
python scripts/mio_rig/atlas.py
python scripts/mio_rig/atlas.py --html
python scripts/mio_rig/verify.py
python scripts/mio_rig/check_studio.py --offline
python scripts/mio_rig/check_faces.py
python scripts/mio_rig/showcase.py
python scripts/mio_rig/showcase.py --sleeves
python scripts/mio_rig/showcase.py --wardrobe
python scripts/mio_rig/package.py
python scripts/mio_rig/check_kit.py
```

`check_studio.py --offline` はスタジオを開き、書き出しボタンで生成した透過ライブ版を検証後、`output/Mio-live.html` に保存します。あわせてオフショルダーの試着から `output/Mio-off` の HTML、PNG、PSD、JSON を書き出し、PSD を再合成して PNG と比較します。実際に画面から書き出した設定 JSON から、8秒間の動画も作れます。次のコマンドでは `Mio-look.json` に任意の書き出し設定を指定します。

```sh
python scripts/mio_rig/showcase.py --look Mio-look.json --output Mio-look.mp4
```

## 検証とダッシュボード

- `check_faces.py` は単独版をオフラインの Chrome で開き、左右の目・瞳色・眉・口・頬紅・肌色・眼鏡・チェーン・前髪の全602,112設定を描画します。各設定で顔領域の不透明度、表示レイヤーの集合、基準姿勢の変換行列を検査します。眼鏡なしのときもチェーンの設定値を両方試します。後ろ髪と衣装は順に切り替えます。結果は `qa/face-checks.json`、左右の目の一覧は `qa/face-grid.png` にあります。
- `verify.py` は眉とまつ毛の間隔、前髪から見える眉、瞳と反射の範囲、眼鏡の35位置と白目の重なり、全口形の中心を検査します。`check_studio.py --offline` は首の傾き・視線・まばたき・瞳色を変えた432条件で目を画素単位で検査し、左右の目49通りに発話16コマを組み合わせた784条件で閉眼と口の追従を確認します。
- `export_psd.py` は一時 PSD を再読込し、レイヤーの順、名前、可視性、位置、全画素、合成プレビューを照合してから保存します。ブラウザで選んだ衣装の PSD 出力は独立した実装です。
- `verify.py` は PNG の透過率、元画像のハッシュ、全レイヤーに到達できること、WebP と実寸の画素一致を検証します。接続試験は基準姿勢でアルファ値が95を超える領域を抽出し、4,200画素を超える連結成分の数を調べます。腕1,008件、脚120件の条件では各対象が1成分です。さらに、手や後ろ髪を外した左右の肩の中心部（半径22 px）でアルファ値220未満の画素を検出します。制服とストリートは3サイズ・両側・7ポーズの84条件で、袖山（半径68 px）の肌色変更時の差を乗算済みRGBで検査します。差の閾値は各色25です。目・口・あごは基準点から各軸3 px以内か確認します。オフショルダーは袖帯が上腕の外縁まで届くか42条件、袖口の前後関係、裏地の見え方、肌に落ちる影を4肌色を含む168条件で調べます。追加袖への切替は98条件です。目視用には `qa/shoulder-grid.png`、`qa/bands.png`、`qa/face_detail.png` を収録しています。
- 色の検査は、輪郭とハイライトを除いた同じ位置で、鎖骨付近3種と上腕28種を4肌色で比較します。336組の各組についてチャンネルごとにRGBの中央値の差を取り、その絶対値の最大を記録します。振袖の手首は3色、左右4ポーズ、4肌色の96条件で、布に隠れず肌色が切り替わることを確認します。
- `check_studio.py --offline` はオフラインの単独版とローカルの模擬応答で、原画からの試着、全148個の選択値、全1191層、下書き、取り消し、PNG 交換、各形式の書き出し、ダッシュボードの反映と再読込を確認します。肩の接合は9衣装・7ポーズ・5時点を左右別に、髪や手を除いた描画で確認しています。オフショルダーでは左右70件で上腕と裏地、前布、落ち影、袖帯の変換行列も照合します。残り7種類の袖490件と振袖の手首120件も、実際の描画時の関節との変換行列を照合します。配信中のサービスとは通信しません。
- `package.py` は完成したファイルだけを明示したリストから収録します。前版と同じ条件で作成した比較画像がある場合は `--comparisons` で `qa/sleeve-fit.png`、`qa/sleeve-detail.png`、`qa/sleeve-other.png`、`qa/tailoring.png`、`qa/wrist-match.png`、`qa/skin-match.png` を加えられます。`check_kit.py` は ZIP を別フォルダに展開し、SHA-256 と案内画面の6画面幅、試着、編集、再生を確認します。
- ダッシュボードの「組み立て」または「衣装」で開き、「反映」でブラウザの `km.mioModel` に保存します。閉じるだけでは変更しません。単独版の下書きとは分かれています。「旧版」で従来の103層に戻せます。「待機動画」は前回の固定映像です。
- `crates/kamimusuhi-resident/build.rs` が Web 公開用ディレクトリ直下の許可した拡張子とファイル名だけを登録します。素材はコンパイル時に埋め込まれます。原画帳、制作 PSD、個別 PNG、ZIP はこの一覧の対象外です。

```sh
python -m unittest scripts.mio_rig.test_export_psd
python -m unittest discover -s scripts/mio_parallax
python scripts/mio_parallax/check_dashboard.py
cargo test --offline -p kamimusuhi-resident --lib server::usage_tests::mio_
```
