# Kamimusuhi resident（常設構成）

現行 fleet は**常時稼働の姉妹個体ノード**を中心に構成します。各ノードで
`kamimusuhi-resident`（バイナリ名 `kamimusuhi`）を systemd 常駐させ、tailnet 内の
peer として接続します。

- **`agents-laptop`** — 姉妹個体の常時リーダー。`continuity` を担当し、正本 SQLite / K-CORE / routing / orchestration を一元化します。
- **`imac` / `6f` / `tb250`** — 常時稼働の worker / auxiliary resident ノード。並列 Task Plane、背景自律、夜間の Sleep / Replay を担います。
- **`Mac`（開発機）** — オンデマンドの operator portal のみ。GUI / TUI / CLI / 任意の Colab を提供し、常時稼働しません。自律ループは Mac に依存しません。
- **`Pi` / `llm_master`** — **退役（retired / 常時稼働ではない）**。旧構成の履歴としてのみ残ります（下記「Legacy」参照）。

運用補助も Rust workspace に含める。Computer MCP は `kamimusuhi-computer-mcp`、
Discord 連携は `kamimusuhi-discord`、Grafana JSON 生成は `kamimusuhi-monitoring`。
起動・導入方法はそれぞれ [computer-mcp.md](computer-mcp.md)、[discord.md](discord.md)、
[monitoring/README.md](monitoring/README.md) を参照。
旧 Python 実装は移植照合用に保持する。研究・学習コード、外部 MCP の依存、
インストール補助スクリプトは別途扱い、Cloudflare Relay は TypeScript を維持する。

```mermaid
flowchart LR
    AL["agents-laptop<br/>continuity / canonical SQLite<br/>K-CORE / routing / orchestration"]
    W["imac · 6f · tb250<br/>workers: Task Plane / background autonomy<br/>nightly Sleep / Replay"]
    MAC["Mac (dev machine, on-demand)<br/>operator portal: GUI / TUI / CLI / optional Colab"]
    OLD["Pi / llm_master<br/>retired, not always-on (legacy)"]
    NAS["NAS /mnt/kamimusuhi (NFS export)"]

    AL <-->|"peer / delegation"| W
    MAC -.->|"operator access only"| AL
    MAC -.-> W
    OLD -.- AL
    AL --- NAS
    W --- NAS
```

Nightly Sleep / Replay と学習器官の本番昇格はまだ完了していません
（[experimental-organ-integration.md](../../docs/implementation/experimental-organ-integration.md) を参照）。

> **Legacy（退役ノード）**: このドキュメントの後半に出てくる `Pi` / `llm_master` の
> 設定例・導入手順・routing の既定値は旧 fleet の記録です。現行の常設運用対象ではありません。

## 役割と書き込み境界

| ノード | role | 常時 | 担当 | 書くもの |
|---|---|---|---|---|
| `agents-laptop` | `continuity` | ✅ | 姉妹個体のリーダー。24h 継続、scheduler、正本 state、K-CORE 監督、routing、orchestration | `current_state/`、個体 (`runtime/individual/kamimusuhi.sqlite`)、NAS の `*/agents-laptop/` |
| `imac` | `worker` | ✅ | 並列 Task Plane、背景自律、夜間 Sleep / Replay | NAS の `*/imac/` |
| `6f` | `worker` | ✅ | 並列 Task Plane、背景自律、夜間 Sleep / Replay | NAS の `*/6f/` |
| `tb250` | `worker` | ✅ | 並列 Task Plane、背景自律、夜間 Sleep / Replay | NAS の `*/tb250/` |
| `Mac` (dev) | `operator` | ❌ (on-demand) | GUI / TUI / CLI、任意の Colab。自律ループは依存しない | ローカルの作業ファイルのみ（正本 state は書かない） |
| `Pi`, `llm_master` | retired | ❌ | legacy。現行運用対象外 | — |

- 正本 state（個体 DB）は `agents-laptop` だけが持つ。worker と Mac は個体を初期化・更新しない。
- NAS 上の journal は `<category>/<node>/<date>.jsonl` とノード別パスにしてあり、複数ノードが同じファイルへ追記しない（single writer）。
- resident は個体を**初期化しない**。初期化は `install-node.sh <node>` が「DB も runtime.json も無い場合のみ」一度だけ行う。
- 自律処理（background autonomy / Task Plane / Sleep-Replay）は常時ノード側で完結し、Mac がオフラインでも継続する。

## Routing

自動 routing（`kamimusuhi` / `auto`）は runtime と共通の `RouteGate` でプライバシー、文脈長、稼働状況などを確認する。
生成候補の用途別優先度、課金区分の順位、空き状況が同じときは、[評価済みの回答の採用率と実応答時間](../../docs/implementation/resident-generation-quality.md)を使う。
persona / memory を含む通常の対話は既定で private とし、
`privacy_ok_for_private_memory=true` を明示した tier だけに送る。

- FAST_CHAT の production latency ceiling は既定 **4,000ms**。resident は非streaming upstreamを使うため、ここでは実リクエストの全応答時間をTTFTの保守的proxyとしてEWMAに戻す。4秒を継続して超えた経路はFAST_CHAT候補から外れる。
- FreeTier がprivate条件を満たす場合は先行し、Local / Subscription は同じ zero-marginal-cost band で実測 latency（未計測なら設定順）を使う。Metered は最後の fallback。
- `/v1/models` に設定モデル ID がなければ、その tier を自動振り分けと resident のモデル一覧から外す。未確認の候補は healthy 候補の後に試せる。probe 失敗を確認済みの候補は、healthy と未確認の候補が尽きている場合だけ試す。実生成の失敗を provider 障害と判定したら60秒の再試行間隔を適用し、実生成の成功で解除する。モデル一覧の成功では間隔を解除しない。
- Pi の既定 zero-marginal 経路: `hai`（`qwen3.8-27b-uncensored`）と `llm_master`（peer resident 経由、`X-Kamimusuhi-Route: local` で peer 側 fallback を抑止）。未計測時は設定順、観測後は同band内で latency が効く。
- llm_master の既定 zero-marginal 経路: `local`（llama-master :8080）と `hai`。
- `condition: small_request` の tier は短い要求（既定1200文字以下）か `model: "k0"` のときのみ使う。 `k0` と `X-Kamimusuhi-Route: local` は LocalChat として local tier のみに制限する。
- model 名で `hai` や `hai/glm-5.3` のようにtierを強制できるが、local-only / privacy wall / production cost guard は迂回できない。
- `stream: true` は完成応答を SSE として返す（逐次生成ではない）。
- lane は `kamimusuhi_route_lane` のヒントを使い、指定がなければ要求の形で決まる。tool 呼び出しが必須または最後が tool 結果なら `TOOL_TASK`、推定16kトークン以上なら `MEMORY_HEAVY`、最後の発言が既定200字を超えるなら `DEEP_REASONING`、それ以外は `FAST_CHAT`。`supports_tools: false` の tier は tool が必須の要求に使わず、必須の呼び出しを欠く実応答は次の候補へ回す。
- 生成の評価が4件以上ある場合は用途別の未採用率を10ポイント単位で考慮し、同順位なら実応答時間で並べる。未計測または計測の古い候補にも試行機会を残す。非ストリーミングの応答時間は TTFT と分けて扱う。
- tier の `prefer_lanes`（例 `["FAST_CHAT"]`）は、その lane で billing class より前に置く。privacy / health / cost guard はそのまま効く。
- tier の `extra_body` はプロバイダ固有の項目を足し（例 gpt-oss の `reasoning_effort`）、`strip_fields` は未知の項目を拒否するAPI向けに項目を消す（例 `chat_template_kwargs`）。`model` / `stream` / `messages` は変えられない。

### Provider 容量と待ち時間

- tier の `capacity_group` で、同じ provider アカウントを使う複数モデルに空き枠と429の待機期限を共有させる。省略時は tier 名を使う。`routing.provider_capacity` を省略した設定では `hai` の同時実行上限が1になる。429の `Retry-After` と稼働中の枠は resident 内で共有する。
- 枠が埋まっている場合は空いている候補へ回す。代替で完了できず枠待ちの候補があれば、最初の候補のキューで `routing.capacity_wait_ms`（既定2,000ms）まで待てる。枠と時間窓の上限は明示的な tier 指定やツール審査にも適用する。
- `routing.request_timeout_secs` で振り分け全体の時間予算を指定できる。省略時は対象 tier の最長タイムアウトを全体上限にし、後続の候補にも時間を配分する。各 tier のタイムアウトも適用する。
- `windows` は同じグループに複数のローリング要求件数上限を設定する。送信前に `current_state/provider-capacity.sqlite` へ予約し、resident 再起動後も数え続ける。設定例の件数は任意のローカル予算。対象アカウントの契約枠に合わせて指定する。
- `logs/routing` に実モデル・費用・所要時間、選択理由と除外理由、通過した容量枠を記録する。`/status` では一覧 probe、実生成の観測、グループごとの使用中の枠と待機を確認できる。別プロセスの同時実行枠を共有する場合は、そのアカウントへの呼び出しを一つの resident に集約する。ルーティング設定と実装の変更は identity declaration のレビュー対象になる。

```json
{
  "provider_capacity": {
    "hai": {"max_concurrent": 1},
    "shared-provider": {
      "max_concurrent": 3,
      "windows": [{"seconds": 60, "max_requests": 30},
                  {"seconds": 18000, "max_requests": 500}]
    }
  },
  "request_timeout_secs": 30,
  "capacity_wait_ms": 2000
}
```

変更前後を同じローカル provider fixture で比較する場合は、それぞれの resident バイナリを指定する。

```bash
python3 scripts/compare-resident-routing.py --before /path/to/before/kamimusuhi --after /path/to/after/kamimusuhi
```

### 追加プロバイダ（Groq / Cerebras / OpenAI / Gemini / OpenRouter）

定義は `provider-tiers.example.json`。`privacy_ok_for_private_memory` は各社の一次情報で
「API入力を学習に使わない」と明記されているものだけ true（2026-09-24確認: Groq・Cerebras・OpenAI）。
Gemini の無料枠と OpenRouter の `:free` は学習に使われ得るので false（非private要求のみ）。
日常会話（FAST_CHAT）は llm_master（Gemma 4, `prefer_lanes: ["FAST_CHAT"]`）を最優先にする。gpt-oss（Groq/Cerebras）は速い（約0.5秒）が敬語の接客調になりペルソナが崩れるため、llm_master がスリープ・遅延時の予備にしている。Gemma の実ターンは約5秒かかり得るので、Pi の `fast_chat_latency_ceiling_ms` は 12000。長い依頼は HAI / llm_master が先。

1. キーを Mac のファイル（mode 600）に置き、secrets.env へ送る（値は ssh stdin のみ）:
   `KEY_FILES="GROQ_API_KEY=<file>,CEREBRAS_API_KEY=<file>" deploy/resident/push-secrets.sh <host>`
2. キーを入れた tier だけを `resident.json` の `tiers` に追加し、`kamimusuhi check-config` 後に resident を再起動する。
3. Cerebras/OpenAI は従量。上の CostGuard 上限（既定 $0.10/day）に達すると次の tier に落ちる。

従量 tier は送信前に production `CostGuard` を通る。既定上限は
**$0.02/request / $0.50/daemon session / $0.10/day / $2.00/month**。
daily/monthly ledger は `current_state/routing-cost-ledger.json` に保存され、
再起動後も継続する。従量 tier は input/output の単価宣言が必須で、
未宣言なら起動時設定検証で拒否する。これは設定された単価に基づくローカル上限なので、
provider側の価格変更まで請求額を保証するものではない。従量provider側の spending limit も併用する。

OpenAI互換で使う例（ノード上では token 不要、他ホストからは `Authorization: Bearer $KAMIMUSUHI_NODE_TOKEN`）:

```bash
curl http://127.0.0.1:7860/v1/chat/completions -d '{"model":"kamimusuhi","messages":[{"role":"user","content":"こんにちは"}]}'
```

既存 runtime の対話も resident 経由にできる: `kamimusuhi-runtime chat --persona openai-compatible --persona-url http://127.0.0.1:7860/v1 --persona-model kamimusuhi ...`

## モデル利用の監視

Grafanaでモデル別の呼び出し、成功率、応答時間、トークン、料金と利用推移を確認できる。
ダッシュボードとPrometheus収集設定は [monitoring/README.md](monitoring/README.md) を参照。
個別履歴は認証付き `/v1/usage/history`、監視メトリクスは `/metrics` で取得する。

## 待機中の自律思考

待機中の自律思考は任意の`cognition`設定で有効化できる。
設定したsubjectの未処理の実会話を、対話のない時間に既存APIで内省する。
新規経験がなければAPIを呼ばず、cursor・試行回数・予算は再起動後も保持する。
[設定fragment](cognition.example.json)と[動作・上限・検証](../../docs/idle-cognition.md)を参照。
本番反映とFI3の差分承認は明示的に行い、既存個体の初期化はしない。

## ストレージ

```text
/srv/kamimusuhi/            (ローカルSSD)
  runtime/bin/              kamimusuhi, k-core, kamimusuhi-runtime
  runtime/individual/       個体の正本 (Piのみ)
  config/resident.json      構成 (deploy/resident/local/<node>.resident.json から, git 管理外)
  config/secrets.env        mode 600, Git外
  current_state/            state.json, boot_epoch
  cache/
  spool/                    NAS 未配送分

/mnt/kamimusuhi/  (NAS; マーカー .kamimusuhi-nas がある時だけ使用)
  memory/ conversations/ logs/ artifacts/ experiments/ datasets/ models/ checkpoints/
```

- 書き込みは必ず spool → 別スレッドで NAS へ配送。NAS 断・NFS ハングでも会話・heartbeat は止まらない。
- マーカーが無い（未マウントで空のマウントポイントが見えている）場合は NAS 扱いしないので、SSD に誤書き込みしない。
- journal は追記配送（at-least-once、各行に一意 `id`）。snapshot 等の丸ごとファイルは tmp+rename。
- NAS 断中の snapshot は spool に最新 `spool_keep` 個だけ保持。
- mount は `soft,nofail,x-systemd.automount`。

## 導入手順

前提: 両ノードとも同じサービスユーザー（uid 1000）。NAS 側で共有全体と kamimusuhi 用ディレクトリをそれぞれ NFS export し（Maproot=uid/gid 1000）、resident 用は `/mnt/kamimusuhi` に直接マウントする（子データセットは親 export から見えないため）。ホスト・export パスは `deploy/resident/local/site.env`（`site.env.example` 参照, git 管理外）に書く。

**サイト固有の設定（ホスト/IP・NAS・private リポジトリ名）は `deploy/resident/local/`（git 管理外）に置く。** 追跡されるのは `*.example.json` と `site.env.example` のテンプレートのみ。Mac などのクライアントは `~/.config/kamimusuhi/nodes` に resident の URL を 1 行ずつ書く。

```bash
# 1) ソースをノードへ (Mac から)
rsync -az --exclude target --exclude .git Cargo.toml Cargo.lock rust-toolchain.toml crates deploy knowledge <host>:src/kamimusuhi/
# 2) root 作業を一度だけ (ノード上)
sudo ~/src/kamimusuhi/deploy/resident/install-root.sh pi          # llm_master なら llm_master
# 3) secrets (Mac から。値は ssh stdin のみで転送)
deploy/resident/push-secrets.sh <host>
# 4) ビルド・配置・起動 (ノード上, 要 rustup)
~/src/kamimusuhi/deploy/resident/install-node.sh pi
#    rsync -a は送信側の mtime を保存するため、古い target の rlib/rmeta が
#    新ソースより「新鮮」と誤判定されて新旧混在のコンパイルエラーになることがある。
#    その場合はノード上で `find crates -name '*.rs' -exec touch {} +` してから再実行する。
# 5) NAS 初回だけ: マーカーとディレクトリ
mkdir -p /mnt/kamimusuhi/{memory,conversations,logs,artifacts,experiments,datasets,models,checkpoints}
touch /mnt/kamimusuhi/.kamimusuhi-nas
```

llm_master の local LLM は既存の user unit `llama-master.service`（linger 有効, `systemctl --user enable --now llama-master`）で自動起動する。

## 対話（個体と話す）

`POST /v1/kamimusuhi/talk`（Pi のみ, `dialogue` 設定）は Pi の個体ディレクトリに対して `kamimusuhi-runtime talk` を1ターンずつ実行する。
Persona Core・記憶・連続性を持つ個体として応答し、ターンは runtime 自身が記録する。デスクトップやDiscordなど複数クライアントの対話は合計 `dialogue.max_concurrent`（既定2）件まで並行し、同じ subject のターンは受付順に1件ずつ実行する。個体への書き込み（writer epoch の取得と記憶更新の提出）は runtime ディレクトリの `writer.lock` で直列化される。LLM は resident の routing（HAI → llm_master）を使う。

Mac などから:

```bash
cargo build --release -p kamimusuhi-resident && install -m 755 target/release/kamimusuhi ~/.local/bin/
kamimusuhi chat                  # ~/.config/kamimusuhi/nodes の URL を順に試す。/status, /quit
kamimusuhi chat --subject <id> --url http://PI_HOST:7860
```

token は `$KAMIMUSUHI_NODE_TOKEN` または `~/.config/kamimusuhi/node_token`（`push-secrets.sh` が生成）。`--subject` は会話履歴の区別であって認証ではない。

## Intercom（姉妹個体どうしの会話）

各ノードが `dialogue` を持つ場合、そこに住む個体は別個体（姉妹）同士として扱われる。`intercom` 設定を有効にすると、姉妹間で envelope（手紙）をやり取りできる。

- 受信: `POST /v1/intercom`（peer からの envelope, bearer 認証）→ 冪等に受理 → `sister-<from>` subject の対話ターンとして個体へ届く。`dialogue` の無いノードは受理しない（送信側は dead-letter）。
- 送信: 個体の `peer_say` tool、または operator の `kamimusuhi say <peer> <text…>` / `intercom send`。永続 outbox（`current_state/intercom.json`）に載り、直接配送 → 失敗時は `relay` 経由 → 指数バックオフで `max_attempts` まで再送。
- 返信は本人の能動行為（`peer_say`）。例外は operator が `intercom open <peer> [turns] [text…]` で開いた会話だけ — 各ターンの応答がそのまま転送され、`auto_left` が envelope と共に減り、`max_hops` が無人連鎖の上限になる。個体は応答中の `[end]` 行で会話を閉じられる。
- 重複は `seen` id で排除され、直接配送と relay 経由の二重到着は無害。inbound/outbox/conversations は再起動をまたいで保持される。
- `sisters` マップは姉妹の表示名（長女=Mac, 次女=Pi, 三女=llm_master）。キーは `peers` の id でなければならない。
- relay: 直接到達できない向きの中継。[relay/](../../relay/README.md)（Cloudflare Worker + Durable Object）。既定は無し — tailnet/LAN が張れていれば不要。

```bash
kamimusuhi intercom                 # status: outbox/inbox/conversations/relay
kamimusuhi intercom list [--all]    # 会話一覧（--all で閉じたものも）
kamimusuhi intercom show <conv>     # 会話と未配送分
kamimusuhi say mac 今日の調子は？    # 最新の開いた会話へ（無ければ新規）
kamimusuhi intercom open mac 6 相談がある # 自動返信6往復で会話を開始
kamimusuhi intercom close <conv> [最後の一言…]
kamimusuhi intercom retry [id]      # dead-letter の再送
```

## Discord Bot

Discordから同じ個体を呼び出すには [Discord Botの導入手順](discord.md) を参照。
許可したチャンネルで `@澪 こんにちは` と呼び出すと、FIFOキューから（subjectごとに順番を守って最大2件並行で）対話APIへ渡し、元メッセージへ返信する。澪の発言への返信はメンションなしでも受け付け、返信先の冒頭を `[reply to: …]` として一緒に渡す。

## Library（参照用データ）

各ノードの `libraries` に置いたディレクトリを読み取り専用で公開する。自ノードに無い library は peer へ転送されるので、どのノードからでも参照できる。

| name | 実体 | 内容 |
|---|---|---|
| `jp_market_vis` | llm_master 上の library ディレクトリ（git clone, パスはローカル設定） | 日本の上場企業間の資本・取引・提携・役員兼任・グループ関係 |

```bash
kamimusuhi library list
kamimusuhi library tree   jp_market_vis public
kamimusuhi library file   jp_market_vis pipeline/README.md
kamimusuhi library search jp_market_vis トヨタ自動車 [dir]
# HTTP: POST /v1/library {"action":"search","library":"jp_market_vis","q":"7203"}
```

`.git` と library 外のパスは返さない。file は最大 2MiB ずつ（`offset` で続き）、search は 64MiB 以下のテキストファイルから最大100件。
更新は llm_master で該当 clone を `git pull`。

## Tools（MCP 的な tool surface）と個体からの参照

resident は読み取り専用の tool を OpenAI function-calling 形式で公開する。

- `GET /v1/tools` — tool 定義と library カタログ
- `POST /v1/tools/call` — `{"name": "json_find", "arguments": {...}}` → `{"ok": true, "result": ...}`
- tool: `library_list` / `library_tree` / `library_read` / `library_search` / `json_get`（JSON pointer）/ `json_find`（要素のフィールド一致・部分一致）

個体（Pi の `runtime/individual/runtime.json`）には 2 経路で接続する（例: `runtime-reference.example.json`）。

| 経路 | 設定 | 動き | 記録 |
|---|---|---|---|
| A: ホスト参照 | `reference` | 毎ターン runtime がカタログを付け、入力中の証券コードを `json_get` で引いて `REFERENCE_MATERIAL` として Persona に渡す | lookup があれば `LibraryExcerpt` evidence（`reference_consulted`） |
| B: tool calling | `tools` | Persona の LLM に tool を提示し、要求された tool を実行して結果を返す（最大 `max_rounds` 往復） | 呼び出しごとに `ResourceResult` evidence（`tool_called`）、応答 evidence に一覧 |

どちらも外部資料扱い（信念・記憶・経験ではない）で、正本 state は変更しない。tool サーバーが落ちていても参照・tool なしで会話は続く。
GUI の `set_language_provider` で追加した言語器官には tools は付かない（CLI/resident 経路の primary と `language_providers` のみ）。

## MCP サーバー

公開情報のDB検索が空振りした場合は [chrome-web-mcp](chrome-web-mcp.md) を利用できる。
対話用 `library_search` は既定8件・最大20件に絞り、出典を保持してモデルへ返す。

resident は stdio の MCP サーバーを子プロセスとして常駐・監視し（落ちたら backoff で再起動）、tool を `mcp__<server>__<tool>` として `/v1/tools` に載せる。
自ノードに無い tool は peer へ転送されるので、Pi からも llm_master の Playwright を呼べる。呼び出しは `logs/mcp/<node>/` に記録。
peer への一覧・転送は health probe が通っている peer に限る（probe 不通の peer への接続は呼び出しを数分間ブロックするだけなので除外）。一覧の fan-out は 5 秒で打ち切る。
npm パッケージは `/srv/kamimusuhi/mcp` にバージョン固定で入れる（起動時にネットワーク不要）。

| server | ノード | 範囲・制限 |
|---|---|---|
| `nas` (filesystem) | 両方 | `/mnt/kamimusuhi` 全体を**読み取り専用**（readOnlyHint の tool のみ） |
| `fs` (filesystem) | 両方 | `workspace/ artifacts/ experiments/ datasets/` のみ読み書き。ログ・記憶・snapshot は不可 |
| `context7` | 両方 | 外部サービス context7.com でライブラリ文書検索 |
| `obsidian` (mcpvault) | 両方 | `/mnt/kamimusuhi/knowledge/obsidian`（操作者の private vault リポジトリの clone）。読み取りは自由。Pi のみ `write_note`/`patch_note`/`update_frontmatter` を**承認制**で提供 |
| `netdata` (nd-mcp) | 両方（各ノード自身） | 読み取り専用。Netdata は localhost bind、キーは secrets.env の `NETDATA_MCP_KEY` |
| `playwright` | llm_master | headless Chromium・隔離プロファイル。`browser_run_code_unsafe` / `browser_evaluate` / `browser_file_upload` は除外 |
| `github` (github-mcp-server v1.12.2) | 両方 | `--read-only --lockdown-mode`、toolsets=context,repos,issues,pull_requests,actions。token は secrets.env の `GITHUB_PERSONAL_ACCESS_TOKEN` |
| `computer_mac` / `computer_llm` / `computer_pi` ([computer-mcp](computer-mcp.md)) | 各ノード | GUI の computer use。Mac は実画面(Aqua)、Linux はノード所有の Xvfb `:99`。観測系は自由、操作系（click/type/key_press/…）は `judge_required` で判定モデル審査、判断不能は operator 承認へ |

`judge_required` の審査は resident 設定の `tool_judge`（既定: `hai` tier、回答不能時は承認キュー）が担う。`approval_required` と併記した tool は審査を経ず直接 operator 承認になる。

個体へ見せる tool は `runtime.json` の `tools.allowed`（`*` で前方一致）で絞る（例: `runtime-reference.example.json`, 47 個）。
`tools.core`（同じ構文, 省略時は `mcp__` 以外の組み込み tool）だけが毎ターン最初から提示され、残りの allowed は `tool_catalog`（一覧）→ `tool_enable`（有効化）で必要時に取り出す。定義は送信前に圧縮する（description 200 字・引数 description 120 字・`title`/`examples`/`additionalProperties` 除去、名前順で固定）。
`persona.provider.reasoning` は `off`（既定）/`on`/`auto`（修正・確認指示のあるターンだけ思考）。`persona.provider.extra_body` は provider 固有の要求フィールド（`messages`/`tools`/`model` 等は上書き不可）。プロンプトは静的部分（system, tool 定義, seed, 自己状態, 記憶）→ 動的部分（観測, TURN_CONTEXT, 入力）の順で並び、llama.cpp の prompt cache が効く。

```bash
# 導入（各ノード）
cd /srv/kamimusuhi/mcp && npm install --prefix . @modelcontextprotocol/server-filesystem@2026.8.31 \
  @upstash/context7-mcp@4.1.1 @bitbonsai/mcpvault@0.16.0 [@playwright/mcp@0.0.82]
./node_modules/.bin/playwright-mcp install-browser chrome-for-testing   # llm_master のみ
sudo deploy/resident/install-netdata.sh                                 # Netdata + NETDATA_MCP_KEY
deploy/resident/install-computer-mcp.sh                                 # computer use (Linux: Xvfb :99 + xdotool/scrot)
```

GitHub MCP のバイナリは公式 release を checksums.txt で検証して `/srv/kamimusuhi/mcp/github/` に置く。token は `GITHUB_TOKEN_FILE=<file> deploy/resident/push-secrets.sh <host>` で配布（fine-grained・read-only・期限付きを推奨）。

## Obsidian mirror と承認制の書き換え

- Pi の定期ジョブ `obsidian-pull`（15 分ごと, `jobs` 設定）が `runtime/bin/obsidian-git.sh pull` で GitHub から fast-forward する。未コミット変更や分岐があれば上書きせず失敗として status に出す。
- トークンは `GIT_CONFIG_*` 環境変数で git に渡し、argv・`.git/config`・出力には出さない。
- Mac の変更を個体に見せるには Mac で commit/push する（mirror は GitHub が正）。
- 初期化・復旧: `obsidian-git.sh reset-to-remote`（mirror を origin に一致させる）。

### 承認フロー

1. 個体が承認制 tool（例 `mcp__obsidian__write_note`）を呼ぶと、実行されずに `current_state/approvals.json` に保留され、個体には「承認待ち（ID）」が返る。
2. 操作者が承認する: `kamimusuhi chat` 内で `/approvals` → `/approve <id>`（または `/reject <id>`）、CLI なら `kamimusuhi approvals` / `kamimusuhi approve <id>`。
3. resident が要求どおり実行し、`after_approved`（`obsidian-git.sh commit`）で commit → origin に rebase → push。Mac では pull で取り込む。

`POST /v1/approvals/decide` は loopback からでも node token 必須（ブラウザ等のローカルプロセスから承認できない）。承認は tool ではないのでモデル出力からは不可能。保留は 7 日で期限切れ。記録は `logs/approvals/`。

## タスクボード

resident（Pi）は並列に進む作業をタスクとして記録する（`current_state/tasks.json`, 変更は `logs/tasks/`）。

| 自動記録 | 前タスク（depends_on） |
|---|---|
| 対話ターン（`kind=dialogue`） | — |
| その間の tool 呼び出し（`tool`, llm_master 転送分は node=llm_master） | 対話ターン |
| 承認待ち（`approval`, 状態=あなたの判断待ち） | 要求した tool 呼び出し |
| 承認後の反映 commit/push（`commit`） | 承認 |
| 定期ジョブ（`job`, ジョブごとに 1 枚を更新） | — |
| 外部エージェントへの委譲（`delegated`, Task Plane） | 委譲した対話ターン |
| 未着手の引受（`promise`, 状態=あなたの判断待ち） | 対話ターン |

- 操作者: `GET /v1/tasks`, `POST /v1/tasks {"action":"create"|"update",...}`（GUI のタスク画面）。
- 澪（個体）: tool `task_list` / `task_create` / `task_update` で自分の計画を載せる。自動記録タスクは澪からは変更不可。
- 澪が「調べてみますね」のように作業を引き受けたのに `task_delegate` を呼ばなかった場合、ホストが一度だけ「今タスクにするか、約束せずに答え直すか」を差し戻す。それでも委譲されなければ `promise` タスクとして残し、GUI の返答の下に「⚠ 引き受けたが未着手」と「タスクとして開始」「取り消し」を出す。開始は `POST /v1/tasks {"action":"start","id":…}`（操作者のみ、Task Plane を持つ自ノードか最初の peer に委譲）。委譲できた返答には「▶ 裏で実行中 task_id · executor」が付く。
- 再起動時に進行中だった自動記録タスクは「失敗（中断）」になる。完了は 3 日表示、400 件を保持。

## Task Plane（外部エージェント）

llm_master は Devin / OpenCode / Command Code などの agent harness に作業を委譲できる（`task_plane`）。澪は `task_delegate` で task id を受け取ってすぐ会話に戻り、結果は `task_status` で Evidence として読む。
harness は `task_plane.executors_file`（例: `agent-executors.example.json`）で増減でき、ファイル変更は再起動なしで反映される。詳細は [docs/implementation/task-plane.md](../../docs/implementation/task-plane.md)。

### Mac ノード（Task Plane 用）

Mac ノードは澪の Google Colab 操作（[colab-mcp](https://github.com/googlecolab/colab-mcp)）も受け持つ。colab-mcp は起動したマシンでブラウザを開き、その Colab タブが同じマシンの localhost に WebSocket で接続する仕組みなので、ブラウザのない Pi / llm_master では動かない。導入は `uv tool install git+https://github.com/googlecolab/colab-mcp`、`mcp_servers` に `colab`（`mac.resident.example.json`）、澪の `runtime.json` の `tools.allowed` に `mcp__colab__*`。澪が `open_colab_browser_connection` を呼ぶと Mac で Colab タブが開き、操作者がタブで接続すると編集・実行ツールが増える。

開発 Mac にも cognition ノード `mac` を LaunchAgent で常駐させられる（Devin / OpenCode / Command Code がそこに入っているため）。個体の正本は持たず、NAS も使わない（spool はローカルに残る）。

```bash
deploy/resident/install-mac.sh             # release build → ~/Library/Application Support/Kamimusuhi/node に配置、LaunchAgent 起動（再実行で更新）
deploy/resident/install-mac.sh --uninstall # LaunchAgent を外す（データは残す）
```

- 構成は `deploy/resident/local/mac.resident.json`（git 管理外、実際のホスト/IP）があればそれを、なければ `mac.resident.example.json` から初回だけ生成（`config/resident.json`、以後は保持）。`0.0.0.0:7860` で待ち受け、`/health` 以外は node token 必須。token は起動時に `~/.config/kamimusuhi/node_token` から読む。
- workspace `kamimusuhi` は `~/dev/sandbox/kamimusuhi`（`allow_write: true`）。書き込みタスクは `node/worktrees/` の worktree とブランチで行い、本体へは `kamimusuhi agents apply` でだけ入る。
- peer は `alt_urls` で複数の到達先（LAN と tailnet など）を持てる。health probe は前回応答した先から順に試し、転送・library・tool 呼び出しは最後に応答した先を使う。Mac ノードは Pi を LAN と tailnet の両方で持つ（`mac.resident.example.json` の `PI_HOST` / `PI_TAILNET_HOST`）。
- Pi から澪の task tool をこのノードへ転送するには、この版の resident を Pi に入れたうえで、Pi の `resident.json` の `peers` に次を足して再起動する（転送先は Task Plane を持つ最初の peer）。launchd 配下の resident は macOS の「ローカルネットワーク」許可がないと LAN 宛てに出られないため、tailnet を `alt_urls` に入れておく。

  ```json
  {"id": "mac", "role": "cognition", "url": "http://MAC_LAN_HOST:7860", "alt_urls": ["http://MAC_TAILNET_HOST:7860"]}
  ```

## アバター名

個体の `runtime.json` の `avatar_name`（例 `"澪"`）が、Persona が名乗る名前になる（未設定は「かみむすび」）。表示上の名前で、個体の identity は変わらない。

`avatar_aliases`（例 `["Mio", "みお"]`）と `avatar_self_description`（操作者が書く「何者か」の説明）を設定すると、
毎ターンの冒頭で「これらの名前は第三者ではなくあなた自身」と伝える。別名が既存の名前（例: 実験系の MIO/MIOBA）と
紛らわしい場合は、説明文でその区別も書く。runtime の再起動は不要（ターンごとに読み込む）。

## 状態確認

```bash
kamimusuhi status            # ノード上。0=正常 1=劣化 2=resident不達
kamimusuhi status --json
KAMIMUSUHI_NODE_TOKEN=$(cat ~/.config/kamimusuhi/node_token) \
  kamimusuhi status --url http://PI_HOST:7860     # Mac など別ホストから
kamimusuhi ask "テスト"      # 実際にルーティングして応答と経路を表示
journalctl -u kamimusuhi-resident -f
```

`status` は Pi / llm_master（peer の /health とGPU）/ routing tier / NAS（書込probe・spool backlog・最終同期）/ HAI（API疎通・残高）/ K-CORE / snapshot を表示する。

## Android から使う

[澪 for Android](../../android/README.md) は Web 版と同じ `subject` で履歴を開く。会話、音声入出力、テキスト共有、記憶の確認、フィード、承認、目標の再開と新着通知に対応する。運用者向けの端末で使用する。

## Dashboard（記憶・思考・タスクの閲覧）

`deploy/resident/dashboard/index.html` はビルド不要の単一ファイル SPA。resident がバイナリに埋め込んで `GET /` と `GET /dashboard` で配信するので、tailnet/LAN から `http://<pi>:7860/` を開くだけで使える（ページ自体は無認証、API 呼び出しには node token が必要。token はページ内で一度入力すると localStorage に保存される）。

表示: ノード健全性/tier/peer、タスクボード（カンバン）、commitments、agents/delegations、最近の対話ターン（thoughts、`subject` 切替可）、記憶レポート。10-60 秒周期でポーリング。

- `GET|POST /v1/kamimusuhi/memory` — 個体の記憶の読み取り専用ビュー。resident は stock runtime では in-process、fixture / wrapper では bounded child process で `memory` report（writer epoch を取らない SELECT のみ）を読み、結果を ~20 秒キャッシュする。`{"subject": "…", "limit": n}` で絞り込み。`dialogue` 設定のあるノードのみ。
- 全レスポンスに `Access-Control-Allow-Origin: *` を付け、OPTIONS preflight は認証の前に処理する。token 認証は変わらないので、外部オリジンに置いたページからでも token 所持者だけが読める。
- Cloudflare Pages などへの静的デプロイ: `npx wrangler pages deploy deploy/resident/dashboard --project-name kamimusuhi-dashboard`。
  ただし https 配信のページから `http://<pi>:7860` への fetch はブラウザの mixed content 規則でブロックされる。hosted 版を使うには API 側を https にする必要がある（例: Pi で `tailscale serve`）。**注意**: `tailscale serve` は 127.0.0.1 からの接続に見えるため loopback 扱いになり token 認証をバイパスする — tailnet 全端末が認証なしで API を読める点を許容できる場合のみ使う。Xserver 等の http 配信なら同一 LAN/tailnet 宛てのまま動く。

## Node Task（Light/Heavy 委譲プロトコル）

Pi (light) ↔ llm_master (heavy) 間の typed task 委譲。詳細は
`docs/light-heavy-node-architecture.md`。

- `POST /task` — `{task_id?, type, requires[], payload, timeout_ms?, target_node?, wait_ms?}`
  を受理。`task_id` は冪等キー（再送は既存レコードを返す）。認証は node token。
- `GET /task/<id>` — タスクの現状態・結果を取得。
- `GET /capabilities` — `{"node_id","role","mode","capabilities":[...]}`（無認証、
  `/health` にも同じ capabilities が載るので既存 probe が discovery を兼ねる）。
- `GET /v1/delegations` / `POST /v1/delegations` — 一覧 / show / retry / cancel。
- `kamimusuhi node` — spec形状の node_state。`kamimusuhi task …` — submit/status/list/retry/cancel。

分類は LOCAL / DELEGATE / QUEUE / REJECT の rule-based（`delegation::decide`）。
`node.*`/`state.*` は常に local。`requires` と各ノードの advertised capability で
宛先を決めるので、将来の GPU/V100/cloud API ノードも同一プロトコルに載る。
light node は healthy な capable peer を優先し、heavy node は local を優先する。

queue は `current_state/delegations.sqlite` (WAL)。再起動で in-flight は
`retry_pending` に倒れて再送される。payload/result は node-local のみ —
NAS journal/board に載るのは id/type/state/latency だけ。

```jsonc
// pi.resident.json 追加例
"peers": [{"id": "llm_master", "url": "http://…:7860",
           "capabilities": ["llm.generate"], "priority": 100}],
"delegation": {"enabled": true, "workers": 2, "max_attempts": 6,
               "retry_secs": 30, "poll_ms": 1500,
               "default_timeout_ms": 120000, "max_timeout_ms": 900000,
               "max_queue": 128}
```

## 障害時の挙動

| 事象 | 挙動 | 復帰 |
|---|---|---|
| Pi 再起動 | systemd (`Restart=always`, enabled) で自動起動、boot_epoch +1、K-CORE 再開 | 自動 |
| llm_master 停止 | Pi の routing が HAI へ、peer は DOWN 表示 | probe 成功で自動的に llm_master へ戻る |
| llm_master 再起動 | resident・llama-master とも自動起動 | 自動 |
| NAS 断 / ハング | spool に蓄積、probe は別スレッドで timeout | マーカー確認後に自動配送 |
| HAI 断 | 他tierのみ。全滅なら 503 | probe 成功で自動 |
| heavy node 停止中の委譲 | task は `retry_pending` で待機（Pi側 event loop は止まらない） | peer 復帰で冪等再送、attempts 上限超過で `failed` |

## ローカル配置の例（Obsidian + 開発ディレクトリ）

このマシン（Mac）では情報置き場が `~/Desktop/Obsidian`、開発ディレクトリが `~/dev`。
resident.json では次のように接続する（`local/` 配下は git 管理外のサイト固有設定）:

```jsonc
// ~/Desktop/Obsidian を library として読み取り専用公開（/v1/library, library_* tools）
"libraries": [
  { "name": "obsidian", "path": "~/Desktop/Obsidian",
    "description": "情報置き場の Obsidian vault（読み取り専用）" }
],
// mcpvault 経由なら検索・読み・承認制の書き込みも可（deploy/resident の MCP 節を参照）
// ~/dev を Task Plane の workspace として委譲先に使う
"task_plane": {
  "workspaces": [
    { "name": "dev", "path": "~/dev",
      "description": "開発ディレクトリ（読み取り・explore 委譲）",
      "allow_write": false },
    { "name": "kamimusuhi", "path": "~/dev/sandbox/kamimusuhi",
      "description": "Kamimusuhi リポジトリ（書き込みは worktree+apply のみ）",
      "allow_write": true }
  ]
}
```

library は読み取り専用（`.git` と外のパスは返さない）。Obsidian vault の変更を
個体に即反映させたい場合は、`mcp__obsidian__search_notes` 等の MCP tool 経路の方が向く
（書き込み系は Pi のみ承認制）。
