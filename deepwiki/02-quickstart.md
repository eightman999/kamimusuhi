# 02　ローカルで動かす

[← 全体図](./01-overview.md)　·　[Wiki](./README.md)　·　[HTTP と CLI →](./03-api-reference.md)

| 手元の状態 | 始める場所 | 残るデータ |
|---|---|---|
| モデルも認証キーもない | [A 一時デモ](#a-一時デモ) | 終了時に片付ける |
| この PC に OpenAI 互換のモデルがある | [B 個体を作成](#b-個体を作成) | 自分で指定した新しいディレクトリに保存 |
| すでに `resident.json` がある | [C 再開](#c-再開) | 既存の保存先を使用。`setup` は不要 |

以下は macOS / Linux のシェルを想定しています。リポジトリ直下で作業します。必要なものは Rust 1.92.0 と Cargo、デモと文書検査には Python 3.9 以降です。`rustup` は [rust-toolchain.toml](../rust-toolchain.toml) を読みます。初回はツールチェーンと依存の取得、コンパイルに時間がかかります。

## A 一時デモ

```bash
python3 scripts/demo-local.py
```

[スクリプト](../scripts/demo-local.py) が二つの実行ファイルをビルドし、一時ディレクトリと空きポートを使います。認証情報やモデル設定を引き継がない環境で、次を実行します。

1. 別プロセスが模擬資源を切り替え、同じ個体、保存済みの変更、関係の証拠と Library の資料片を復元します。
2. 新しい個体を作り、二重作成を拒否します。モデル名を変えた設定は `doctor` が検出します。
3. ループバックの固定応答サーバーに対して、モデルへの問い合わせと個体との対話をそれぞれ実行します。
4. 停止したノードのディレクトリを退避し、同じ場所に復元します。再起動後、`reader` の会話には入力と返答の根拠が戻り、`visitor` には混ざらないことを検査します。

最後の `PASS  Temporary local demo complete.` と終了コード 0 が合格の目安です。`KAMIMUSUHI_NODE_TOKEN unset` の警告は、このデモがローカル限定で動いているときにも出ます。

### 画面も開く

```bash
python3 scripts/demo-local.py --interactive
```

端末に表示された URL を開いてください。ポートは実行ごとに変わります。左上の会話一覧から `reader` を選ぶと引き継いだ例が読めます。`/admin` ではタスク、記憶、推論経路を確認できます。一般の入力には固定文が返ります。Ctrl+C で終了するとこのデモの会話も消えます。

![一時デモで reader を選んだ画面。再起動の前後で本棚のラベルについて二往復している](./images/local-reader.png)

「薄明色」は、再起動後に推論先へ渡した履歴を検査するための合言葉です。別の会話 `visitor` にはこの記録が入らないことも確認します。

この確認で測っているのは、履歴の出典と送受信の経路です。ローカル LLM の品質を確かめるには次の手順を使います。従来の実験出力を手元に残す場合は `bash scripts/demo-v0.1.sh .local/handoff-01` を実行します。再実行には別の空のパスを指定してください。

## B 個体を作成

### 1 推論先を確認する

この PC ですでに動いている、認証不要の OpenAI 互換 HTTP サーバーを使います。標準の接続先は `127.0.0.1:11434` です。`GET /v1/models` が `data[].id` を返し、`POST /v1/chat/completions` で応答できることを確認します。

```bash
curl --noproxy '*' -fsS http://127.0.0.1:11434/v1/models
```

返ってきたモデル ID をシェル変数 `MODEL` に設定します。下の `your-local-id` は置き換えてください。`setup` はモデルを導入・起動せず、通信も行いません。推論先自体の外部転送設定は別途確認してください。

### 2 初回のみ作成する

```bash
cargo build --locked -p kamimusuhi-resident -p kamimusuhi-runtime \
  --bin kamimusuhi --bin kamimusuhi-runtime
unset KAMIMUSUHI_LLM_PROVIDER
K=./target/debug/kamimusuhi
ROOT="$PWD/.local/my-local"
MODEL='your-local-id'
"$K" setup --root "$ROOT" --model "$MODEL"
```

- 例は標準のビルド先です。`CARGO_TARGET_DIR` を変更している場合は、その中の `debug/kamimusuhi` を使います。`kamimusuhi-runtime` は同じ場所に置きます。
- `--port 7860` は resident、`--provider-port 11434` はモデルの待受ポートです。両方とも `1..65535` で、異なる番号を指定します。モデルのポートが違う場合は上の `curl` も合わせます。
- `--root` は**存在しないディレクトリ**を指定します。空の既存ディレクトリも拒否します。設定と個体の ID、ローカル URL が表示されます。設定には絶対パスが入ります。
- 生成する設定には、ループバックの推論先を一つだけ登録します。個体の送信範囲は `local-only`、判断はルールベース、フィードは手動生成、Muse バックアップ連携は無効です。

```text
.local/my-local/
├── config/resident.json                  起動に使う設定
├── runtime/individual/
│   ├── kamimusuhi.sqlite                 個体と根拠、正式に採用した記録
│   ├── runtime.json                       個体の設定
│   ├── identity-manifest.json             確認済みの構成
│   └── trace.jsonl                        実行の記録
├── current_state/                         起動後の状態、ロック、起動番号
└── spool/                                 対話の受付と結果、運用ログ
```

## C 再開

### 1 端末 A で確認して起動する

初回と再開時で同じコマンドを使います。以前に作成した場合は設定ファイルのパスを合わせてください。

```bash
unset KAMIMUSUHI_LLM_PROVIDER
K=./target/debug/kamimusuhi
export KAMIMUSUHI_CONFIG="$PWD/.local/my-local/config/resident.json"
"$K" doctor && "$K" serve
```

`doctor` はモデルに問い合わせません。`fail` があれば [診断と復旧](./09-operations.md) で原因を切り分けます。`skip` は検査対象外です。複数ノード構成の宣言など、実行中にしか分からない項目があります。

### 2 端末 B で順番に確かめる

```bash
K=./target/debug/kamimusuhi
export KAMIMUSUHI_CONFIG="$PWD/.local/my-local/config/resident.json"

"$K" status --json
"$K" ask "OK と一言で答えてください"
"$K" talk --subject local-user --json "本棚のラベルは薄明色です。"
```

| 段階 | 成功の目安 | 失敗したら |
|---|---|---|
| `status` | `routing.active_primary` が `local`。起動直後は最初の疎通確認まで少し待つ | 端末 A の待受アドレス、推論先の `/v1/models`、設定したモデル ID を照合 |
| `ask` | 返答が空でなく経路が表示される | 推論先が要求と返答の形式に対応しているか確認 |
| `talk` | `response`、`individual_id`、`turn_id`、`task_id` があり、`history_saved` が `true` | [エラーごとの対応](./03-api-reference.md) を参照。結果不明のまま同じ操作を再送しない |

`ask` と `talk` は実際に推論を行います。設定済みの常設環境では外部送信や課金の可能性があるため、先に送信先を確認してください。

### 3 同じ会話を再開する

端末 A で Ctrl+C を押し、再度 [端末 A の手順](#1-端末-a-で確認して起動する) を実行します。端末 B では次を実行します。

```bash
"$K" talk --subject local-user --json "本棚のラベルは何色でしたか？"
"$K" chat --subject local-user
```

個体 ID が同じで、ターン ID は変わったことを確認します。`history_messages` は今回使えた履歴の件数です。答えが期待通りかどうかと、履歴が与えられたかどうかは分けて判断します。対話モードは `/quit` で抜けます。

標準の [チャット](http://127.0.0.1:7860/) は `local-user` をメインの会話に使います。[管理画面](http://127.0.0.1:7860/admin) で同じ名前の履歴を照合してください。`subject` を省略した CLI は `USER` を使うため、画面と同じ会話を見るには明示します。

[← 全体図](./01-overview.md)　·　[HTTP と CLI →](./03-api-reference.md)　·　[診断と復旧](./09-operations.md)
