# 澪の待機動画「夕暮れの湖」

resident のダッシュボードは通常、[組み立て版の澪](../mio_rig/README.md) を表示する。「待機動画」をオンにすると、表情 AUTO・手の連動で待機している間にこの8秒の動画をループする。会話反応、なでる操作、表情指定、着せ替え、骨格やレイヤーの確認中は操作中のモデルを表示する。組み立てスタジオで「反映」を押すと動画はオフになる。「旧版」では従来の103層モデルを利用でき、初期衣装に限り待機動画が有効になる。

## 素材と配置

|奥行き z|ファイル|出典と処理|
|---:|---|---|
|2500|lake.png|遠景用に作成した不透明な湖と山。水面と反射を同じ平面に保つ。|
|1700|ring.png|添付ZIPの 23_Background_Props/Backdrop_Ring.png。微小なノイズを除き、光輪と発光をまとめて回転。|
|1450|sakura.png|同じフォルダの Sakura_Petals.png。輪郭が切れた成分や大きな塊を除き、9枚を散らして循環。|
|1000|mio.png と mio-blink.png|組み立てPSDと旧アバターを参照した、新しい透過立ち絵。手と袖、髪と顔を同一面に保つ。|
|610|crystal.png|11_Accessories_Variants/Crystal_Cyan.png。6個を左右に絞り、楕円軌道と光量を調整。|

元ZIPには背景付きの完成イラストが含まれないため、遠景と人物をそれぞれ作成した。組み立てPSDの合成プレビューは眼鏡の反射が強く、片袖の手が見えない。人物の初回生成時にそのプレビューと従来の mio-neutral.png を参照した。生成には組み込み image_gen を1枚ずつ使い、入力した文面を [art/prompts.json](art/prompts.json) に記録した。外部APIキーは不要。

- 元ZIPの SHA-256 は `b33d80d8b81ca2c74ff348ca50417ff9c363fcfd2a2ae45d1d4069a1e359d9f0`。
- 参照した旧 mio-neutral.png の SHA-256 は `d7a6959086c0a4c7665a90bbf54058388fa82c73d541a651c9c8235c9850622d`。
- 手の補修は帯側の左手のみ。art/mio.png の左上 (425, 780) から300px四方を使い、art/hand.png を位相相関で位置合わせしてマスク内のRGBを合成した。胸元の右手は親指の先が人差し指の奥に見えるため補修していない。閉眼差分は (393, 166) から320px四方のうち目元のみを同じ方式で置き換えた。両方ともアルファを保持し、人物全体に共通の処理として微弱な縁のノイズだけを整えた。
- 生成済みの原画と局所パッチは art/ にある。動画の再作成で画像生成を再実行する必要はない。

## 再レンダリング

Python 3.12、NumPy、OpenCV、Pillow、ffmpeg (libx264)、ffprobe を使用する。CUDA 対応 PyTorch がある場合は自動で選択される。CPU 固定には `--cpu` を付ける。リポジトリのルートで以下を実行する。

```sh
work=artifacts/mio-parallax
python scripts/mio_parallax/prepare.py ~/Downloads/mio_parts_set.zip
python scripts/mio_parallax/render.py "$work/scene.json" "$work/output/mio-parallax.mp4"
python scripts/mio_parallax/verify.py
python -m unittest discover -s scripts/mio_parallax -v
```

prepare.py は scene.json と layers/ を作業先に用意し、アイコンと検証シートも生成する。動きを調整する場合は作業先の scene.json を編集して render.py を実行する。再度 prepare.py を実行すると作業先の設定はこのディレクトリの scene.json に戻る。

- カメラの cam_x、cam_y、cam_z は平行移動の振幅、yaw、pitch は角度の振幅。各面の1pxを基準姿勢で z/f のワールド長にして、カメラ中心を引き、回転と内部行列を掛ける。画像を事前縮小せず、毎フレーム逆ホモグラフィで直接サンプリングする。
- center は基準画面上の中心座標、rot_pivot は素材内のピクセル座標。scale、flip_x/y、bob_x/y、rot_deg、alpha_pulse、freq、phase (1周を1とする)、orbit_rx/ry、orbit_freq で配置と動きを調整する。blink_file と blink_phases は任意。
- wrap を有効にすると外周を edge_feather (既定10px) のコサインで減衰させ、3pxの循環パディングを付ける。scroll_cycles_x/y は1ループで進む整数周。freq と orbit_freq も整数を使う。
- opacity は0〜1、blend は alpha、screen、add から選ぶ。ビネットは全体に vignette で指定する。CPU版は256行単位で処理する。

## 検証と組み込み

verify.py はこの5層の配置を前提に、遠景の余白と結晶が顔や胸元に重ならないことを全フレームで検査する。MP4をデコードし、隣接フレームと末尾から先頭へのRGB平均絶対差を比較する。qa/alignment.png は補修前の人物に同じ投影を適用し、完成画に50%で重ねたもの。qa/hands.png、qa/blink.png、qa/layers.png、qa/loop.png で細部を確認できる。

ダッシュボードが使用するのは output/ の MP4 と2枚のアイコン、および layers/mio.png を mio-neutral.png として置いたもの。配置先は deploy/resident/dashboard/assets/。resident はこれらをコンパイル時に埋め込む。PNGを再更新する場合は index.html のキャッシュ用クエリも見直す。

```sh
cargo test --offline -p kamimusuhi-resident --lib server::usage_tests::mio_
python scripts/mio_parallax/check_dashboard.py
```

後者は Playwright と Chrome が必要。HTTPリクエストをすべてローカルのファイルと模擬APIで処理し、PC幅、モバイル幅での動きの低減、動画取得失敗を確認する。
