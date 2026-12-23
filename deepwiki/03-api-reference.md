# 03　HTTP と CLI

[← ローカル起動](./02-quickstart.md)　·　[Wiki](./README.md)　·　[推論経路の選択 →](./04-resident.md)

以下は [HTTP サーバー](../crates/kamimusuhi-resident/src/server.rs) と [resident の CLI](../crates/kamimusuhi-resident/src/main.rs) の対応表です。`/v1` は API パスの一部です。製品のリリース番号とは独立しています。

## まず一往復する

[ローカル構成](./02-quickstart.md) を起動済みの端末で実行します。`--interactive` のデモでは、端末に出た URL を `BASE` に指定します。`talk` は新しいターンを作るため一度だけ実行します。

```bash
BASE=http://127.0.0.1:7860
curl --noproxy '*' -fsS "$BASE/health"
curl --noproxy '*' -sS -H 'Content-Type: application/json' \
  -d '{"subject":"local-user","message":"今日の会話を始めよう"}' \
  "$BASE/v1/kamimusuhi/talk"
curl --noproxy '*' -sS -H 'Content-Type: application/json' \
  -d '{"subject":"local-user","limit":3}' "$BASE/v1/kamimusuhi/history"
```

`response` が表示する本文、`individual_id` が個体、`turn_id` が個体側のターンです。`task_id` は resident の受付と結果を結ぶ ID です。`history_saved` が `false` の場合も応答は作られています。本文と ID を控え、[復旧手順](./09-operations.md) を確認します。

## 認証と共通形式

- 公開ルートを除き、通常は `Authorization: Bearer <node-token>` が必要です。トークンはノードの `token_env` が指す環境変数で設定します。値をコマンド例や共有ログに残さないでください。
- 直接のループバック通信は認証を省略できます。ブラウザは同じループバックのホスト・ポートから使います。別オリジン、転送元を示すヘッダーのあるプロキシ経由ではトークンが必要です。CORS の事前要求が成功しても操作は認証されていません。
- **承認・却下にはローカルからでもトークンが必須**です。`subject` には利用者ごとの読み取り権限を制限する効果はありません。
- POST の本文は JSON オブジェクトです。読み取り用の引数がなければ `{}` を送ります。通常の応答は JSON で、HTML、静的ファイル、メトリクス、SSE、事前要求には個別の形式があります。
- HTTP/1.1 の 1 接続 1 要求です。ヘッダーは最大 64 KiB、本文は最大 16 MiB、処理中の接続は最大 64 件です。`talk` のメッセージには別の上限があります。

## 公開ルート

| メソッドとパス | 内容 |
|---|---|
| `OPTIONS *` | 任意のパスへの事前要求。204、本文なし |
| `GET /` | 個体と話す画面。HTML |
| `GET /dashboard` | 管理画面。HTML |
| `GET /dashboard/` | 同じ管理画面 |
| `GET /admin` | 管理画面の別名 |
| `GET /admin/` | 同じ管理画面 |
| `GET /assets/*` | 組み込みの画面用素材のみ。澪の原型 `sculpt.gz` は下記の認証対象 |
| `GET /health` | ノード名、役割、起動番号、稼働時間、能力など。生成を伴わない |
| `GET /capabilities` | ノードが提供できる処理の宣言 |

## 状態・利用量・構成の確認

| メソッドとパス | 内容 |
|---|---|
| `GET /assets/mio/sculpt.gz` | 澪の3D原型。直接のループバックまたは認証済みの要求に限定。未導入なら404。キャッシュは `private, no-store` |
| `GET /status` | `node`、`node_state`、`services`、`peers`、`routing`、保存・監視・承認の状態 |
| `GET /metrics` | テキスト形式の監視メトリクス |
| `GET /v1/usage` | 使用量と永続化の健全性 |
| `GET /v1/usage/history` | 使用記録。`limit` は 1〜1000、既定 100。`since` は Unix 秒、既定 0。未知の引数は 400 |
| `GET /v1/identity` | このノードが宣言するモデル、経路などのダイジェスト |
| `GET /v1/identity-context` | ピアを含む宣言と経路の照合情報。必要な宣言が揃わなければ 503 |

`routing.active_primary` は現在の候補です。実際にどこが応答したかは `routing.last_route`、対話単位では `route` と `routes` を読みます。`routing.completions[名前].status` は `unmeasured`、`answered`、`failed` を区別します。

## モデルと個体

| メソッドとパス | 引数と結果 |
|---|---|
| `GET /v1/models` | 利用可能な経路名とモデル。候補がなければ 503 |
| `POST /v1/chat/completions` | OpenAI 互換の `model` と `messages`。応答に `X-Kamimusuhi-Tier`。`stream:true` は完成後に SSE に整形 |
| `POST /v1/kamimusuhi/talk` | `message` と任意の `subject`。応答、ターン、タスク、履歴保存、経路の情報 |
| `POST /v1/kamimusuhi/history` | `subject`、`limit`。ノードごとに参照可能な各保存先の直近 4 ファイルを対象に、該当する直近のターンを古い順に返す。既定 40、範囲 1〜200 |
| `GET /v1/kamimusuhi/memory` | 個体の記憶、自己状態、未決提案、書き戻し状況。既定は全会話を対象に各領域 24 件 |
| `POST /v1/kamimusuhi/memory` | `subject` で関係・エピソードを絞り込む読み取り。`limit` は 1〜200。自己状態と未決提案は個体単位 |
| `GET /v1/kamimusuhi/self_notes` | 個体が書いた作業用のメモを直近 10 件まで取得 |
| `POST /v1/kamimusuhi/self_notes` | `limit` を 1〜50 で指定する読み取り |

`talk` の `subject` は英数字で始まる 1〜64 文字で、使用文字は半角英数字と `. _ -` です。HTTP で省略した場合は `local-user` です。`null` は不正です。`message` は空白だけの入力を受け付けず、UTF-8 で 8,192 バイトまでです。`history` で `*` または `all` を指定すると会話を横断します。どちらも送信先には指定できません。

モデルだけを呼ぶ場合の本文例です。`kamimusuhi`、`auto`、`k0` は自動選択です。経路を明示する場合の規則は [04](./04-resident.md) にあります。

```json
{
  "model": "kamimusuhi",
  "messages": [{"role": "user", "content": "短く挨拶してください"}],
  "stream": false
}
```

### 応答の読み方

| 結果 | 意味 | 次の操作 |
|---|---|---|
| 200、`history_saved:true` | resident の結果記録が保存された | `task_id` で履歴を照合。長期記憶の採用は `memory` で別途確認 |
| 200、`history_saved:false` | 応答は受信済み。結果記録の書き込みに失敗 | 返答を保存し、要確認のタスクと正本を照合。自動再送しない |
| 400 / 401 / 404 | 形式、認証、機能の設定などに問題 | 入力、接続先、トークン、`services.dialogue` を確認 |
| 409、`identity_review_required` | 個体の構成に確認が必要 | `doctor` と宣言を確認。自動承認しない |
| 502、`gate_refused` | 応答の評価で却下 | 失敗記録と試行経路を確認 |
| 502、`generation_failed` / `invalid_response` | 生成の終了または応答本文を確認できない | 推論先とタスクの状態を調査 |
| 503、`intake_unavailable` | 受付記録に失敗し、対話処理へ未送信 | `dispatched:false` と保存先を確認 |
| 503、`history_unavailable` | 履歴の取得に失敗 | 以前の画面を保持し、保存先と接続を確認。200 でも `partial:true` なら欠落の可能性あり |
| 504、`host_unavailable` | 対話プロセスへ入力を渡せなかった | 実行ファイル、設定、`dispatched` を確認 |
| 504、`timeout` または通信切断 | 結果は未確認。処理済みの可能性あり | 受付・結果・外部操作の記録を照合してから判断 |

`history.turns[].kind` は `received`（受付のみ）、`answered`、`failed`、`proposed`（配信前の提案）などです。受付に結果があれば同じ `task_id` でまとめます。`routes_truncated` は全経路を収録できたかを表します。

## 仕事・承認・ノード間通信

| メソッドとパス | 用途 |
|---|---|
| `GET /v1/tasks` | resident のタスクボード |
| `POST /v1/tasks` | `action` を `list`、`create`、`update` から選ぶ |
| `GET /v1/approvals` | 直近最大 50 件の承認記録 |
| `POST /v1/approvals/decide` | `id` と `decision`（`approve` または `reject`）。承認時は操作を実行し得る。HTTP 200 でも `ok:false` なら実行・後処理を確認 |
| `GET /v1/tools` | 公開されているツール一覧 |
| `POST /v1/tools/list` | `local_only:true` でこのノードの一覧に限定 |
| `POST /v1/tools/call` | `name` と `arguments`。ツールによって承認や副作用あり |
| `GET /v1/commitments` | 継続目標の一覧 |
| `POST /v1/commitments` | 作成、進捗更新、再開、終了、放棄、計測など |
| `GET /v1/agents` | 外部作業エージェントの稼働状態。担当ノードがなければ 404 |
| `POST /v1/agents` | `panel`、`delegate`、`status`、`apply`、`discard`、`feedback` など |
| `GET /v1/intercom` | [個体間の通信状況](./06-peers.md)。`storage`、送受信待ち、会話、中継位置 |
| `POST /v1/intercom` | 会話一覧、送信、開始、終了、再試行など |
| `POST /v1/library` | 設定済みの資料を `list`、`tree`、`file`、`search` で読む |
| `POST /task` | ノード間の型付きタスクを提出。`type`、`payload`、`requires` など |
| `GET /task/<id>` | 提出したタスクの状態と結果 |
| `GET /v1/delegations` | ノード間委譲の一覧 |
| `POST /v1/delegations` | `list`、`show`、`retry`、`cancel`。対象指定は `task_id` |

タスクボードの ID とノード間委譲の ID は用途が違います。`talk` の結果を調べる場合は `/v1/tasks` を使います。[仕事の完了判定](./07-tasks-tools.md) も参照してください。

## 外部交流とフィード

| メソッドとパス | 用途 |
|---|---|
| `GET /v1/social` | 外部交流の状態。未設定なら 404 |
| `POST /v1/social` | `status`、`outbox`、`propose`、`initiative`、`verify`、`delete`、`retention` |
| `GET /v1/social/outbox` | 送信を許可された項目 |
| `POST /v1/social/verify` | 配信の確認。`action` を指定する場合は `verify` |
| `POST /v1/social/delete` | 削除要求。`action` を指定する場合は `delete` |
| `GET /v1/feed` | 記事、未読数、生成状況、`manual_only`、次回予定 |
| `POST /v1/feed` | 記事の参照・編集、`update_brief`、`generate_now`、`generate_topic`、既読、資料検索など |

手動生成時は `next_scheduled:null` です。ブリーフの保存と生成の予約は `changed` と `queued` を分けて読みます。明示的な生成要求でキューが満杯のときは 503 と `accepted:false` が返ります。

## resident CLI 一覧

| コマンド | 使い分け |
|---|---|
| `kamimusuhi setup` | 新規のローカル設定と個体を作る。`--root` と `--model` が必須 |
| `kamimusuhi doctor` | オフライン検査。`--json` で `scope`、`ok`、`checks`。失敗ありは終了 1、失敗なしは 0 |
| `kamimusuhi check-config` | 設定の形式と整合性を検査 |
| `kamimusuhi serve` | 常駐サービスを起動 |
| `kamimusuhi status` | ノードの状態。正常 0、劣化 1、状態を取得できないとき 2 |
| `kamimusuhi node` | `/status` の `node_state` を取得 |
| `kamimusuhi ask` | モデルプロキシに一度問い合わせる。`--model` で経路指定 |
| `kamimusuhi talk` | 個体と一往復。`--subject`、`--json` が使える。通信・応答の失敗は終了 1。JSON には `error` と取得できた `http_status`、`task_id`、`dispatched` が入る |
| `kamimusuhi chat` | 個体との対話モード。`/status`、`/approvals`、`/quit` など |
| `kamimusuhi approvals` | 承認記録の確認。`--json` では `approvals` 配列 |
| `kamimusuhi approve` | ID を一つ指定して承認し、許可された処理を実行。`--json` で結果を表示し、`ok:false` なら終了 1 |
| `kamimusuhi reject` | ID を指定して却下 |
| `kamimusuhi library` | `list`、`tree`、`file`、`search` |
| `kamimusuhi agents` | 外部作業エージェントの状態、委任、成果物の審査 |
| `kamimusuhi commit` | 継続目標を管理。別名 `commitments` |
| `kamimusuhi intercom` | 個体間の通信を管理 |
| `kamimusuhi say` | 指定ピアへメッセージを送る |
| `kamimusuhi task` | ノード間のタスクを `submit`、`list`、`show`、`retry`、`cancel` |

実行時は `--config`、または `KAMIMUSUHI_CONFIG` で設定を明示します。クライアントの `--url` は接続先を直接指定します。`talk` と `chat` は両方の指定がないとき、`KAMIMUSUHI_URL` や `~/.config/kamimusuhi/nodes` から接続先を探索します。先頭がフラグに見える本文は `--` の後に置きます。`--help` と `--version` はオフラインで実行できます。

[← ローカル起動](./02-quickstart.md)　·　[Wiki](./README.md)　·　[推論経路の選択 →](./04-resident.md)
