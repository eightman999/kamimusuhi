# 04　resident の起動と推論先の選択

[← HTTP と CLI](./03-api-reference.md)　·　[Wiki](./README.md)　·　[個体と記憶 →](./05-individual.md)

`kamimusuhi serve` は HTTP の受付、モデル接続、運用記録、監視を担当します。個体の確定済みの状態は [runtime](./05-individual.md) が SQLite から復元します。

## 起動時に何が変わるか

1. [設定を読み込み](../crates/kamimusuhi-resident/src/config.rs)、既知のキー、値の範囲、送信先、課金区分などを検査します。
2. [起動処理](../crates/kamimusuhi-resident/src/main.rs) が `node.listen` を確保します。ポートが使用中なら、起動番号を進めずに終了します。
3. 必要なディレクトリを用意し、`current_state/resident.lock` を排他取得します。同じ保存先を別ポートで二重起動することも防ぎます。
4. `current_state/boot_epoch` を読み、次の起動番号を保存します。既存の値が不正な場合は停止します。これは resident の起動番号です。SQLite に書き込む権限の世代 `writer_epoch` は個体側で管理します。
5. [Shared](../crates/kamimusuhi-resident/src/state.rs) に経路、キュー、利用量、タスク、監視情報などを集めます。プローブや各処理が状態を更新し、`/status` はその時点の値を返します。
6. 設定に応じて監視、定期ジョブ、MCP、委譲、継続目標、個体間通信、記憶の停滞チェック、フィードなどを開始します。`kcore` は該当設定がある continuity ノードで起動します。

## 設定の見取り図

[ローカル導入](./02-quickstart.md) は [setup](../crates/kamimusuhi-resident/src/local.rs) が生成します。常設構成は [設定例と運用資料](../deploy/resident/README.md) を参照してください。

| 目的 | 主な設定 | 注意点 |
|---|---|---|
| 待受と保存 | `node.id`、`role`、`listen`、`token_env`、`paths.root` | 保存先は絶対パス。既定のトークン参照名は `KAMIMUSUHI_NODE_TOKEN` |
| モデル | `tiers[].name`、`base_url`、`model`、`billing`、`auth_env` | `base_url` は通常 `/v1` まで。認証情報は環境変数名だけを設定 |
| 経路の制約 | `routing`、`condition`、`prefer_lanes`、`provider_capacity` | モデル一覧での存在、同時実行数、時間窓、価格、混雑、失敗履歴が影響 |
| 個体との対話 | `dialogue.dir`、`runtime_binary`、`privacy` | 既定は `timeout_secs=600`、`max_concurrent=2`、`session_idle_secs=1800`、`host_max=8` |
| 外部操作 | `mcp_servers`、`libraries`、`tool_judge`、`task_plane` | 読み取り、変更、承認、審査の設定を分ける。[詳細](./07-tasks-tools.md) |
| 分散 | `peers`、`intercom`、`delegation`、`nas`、`snapshot` | 通信、計算の委譲、保存先の役割は別。[詳細](./06-peers.md) |
| 自動実行 | `jobs`、`cognition`、`commitments`、`social`、`feed` | 動作と費用を事前確認。ローカル生成設定では `feed.manual_only=true`、`disable_muse_backup=true` |
| 監視 | `intervals`、`memory_stall`、`hai_account`、`paths.spool_warn_bytes` | `status` では未設定の HAI を必須の依存に含めない |

## 何をどこへ送れるか

個体の **runtime から最初の接続先まで** と、**resident から実際のモデルまで** をそれぞれ確認します。前者がローカルでも、後者に外部サービスが設定されていれば、その設定が次の送信先を決めます。

| 判定 | 読む設定 |
|---|---|
| 個体からの送信 | [privacy と locality](./05-individual.md) を照合。ローカル導入は `local-only` と `local_host` |
| 非公開材料 | `routing.private_by_default` は既定で `true`。本文の `kamimusuhi_private:false` で制限を緩められない。公開を許可したノードでも `true` の要求には非公開用の制約を適用 |
| 送信できる tier | `privacy_ok_for_private_memory` で指定。省略時は `local` と `subscription` が許可、`free_tier` と `metered` が不許可。契約や外部送信方針に合わせて個別に明示する |
| 所在地 | `X-Kamimusuhi-Route: local` で `node_local` の経路に限定。ピアには `peer_local_only:true` で同じヘッダーを付けられる |
| 保持方針 | `kamimusuhi_zdr_required` の現行判定は `zdr_ok`、`hai` で始まる名前、または非公開材料を許容する設定を利用。事業者によるゼロ保持の証明には使えない |

`billing:local` は課金区分です。`node_local` はその端末での実行を宣言します。ローカル専用にするなら、登録された **すべての URL とその先の転送設定** も確認します。ツール、ピア、フィード、外部連携の通信はそれぞれ別に管理します。

## モデルを選ぶ規則

[router](../crates/kamimusuhi-resident/src/router.rs) が入力を分類し、[RouteGate](../crates/kamimusuhi-runtime/src/route_gate.rs) が利用条件と観測値から候補を並べます。

- `kamimusuhi` と `auto` は自動選択です。`k0` はローカル課金区分の `LOCAL_CHAT` を選びます。同じ端末に限定したい場合は `X-Kamimusuhi-Route: local` も使います。
- `<tier>` と `<tier>/<model>` は指定経路です。指定時にも非公開材料、保持方針、同一ノード指定、ツール対応、費用などの制約があります。
- 自動選択は明示された経路分類や複雑度を先に見ます。指定がない場合は、ツール利用、推定 16,000 トークン以上の入力、最後の利用者発言が 200 文字超などを手掛かりに、`TOOL_TASK`、`MEMORY_HEAVY`、`DEEP_REASONING`、`FAST_CHAT` に分けます。
- モデル一覧からの欠落、コンテキスト上限、使用量、実際の生成失敗、429 後の待ち時間などで候補が減ります。`prefer_lanes` は条件を満たした候補の優先度に影響します。
- `FAST_CHAT` の初回トークン待ち時間の上限は既定 4,000 ms です。ストリーミングしていない要求では初回トークンまでの時間は不明です。`latency_ms` には全体時間を記録します。

### 費用を調べる

`billing` は必須です。従量制の `metered` には `input_usd_per_mtok` と `output_usd_per_mtok` が必要です。`free_tier` に 0 以外の単価を設定すると検査に失敗します。従量制の送信前の上限は、既定で要求あたり 0.02 USD、プロセスあたり 0.50 USD、日次 0.10 USD、月次 2.00 USD です。日次・月次の台帳は再起動後も引き継ぎます。

これはノード側の予算管理です。`cost_kind=unknown` は額が不明な記録です。事業者の確定額は請求記録と照合してください。観測値は [usage.rs](../crates/kamimusuhi-resident/src/usage.rs) と `/v1/usage/history`、集計は `/metrics` で確認できます。

## 障害を見分ける

| 観測 | 確認できたこと | 次に読む値 |
|---|---|---|
| `/health` が返る | HTTP の受付 | `/status` の `routing.tiers` |
| `configured_model_listed:true` | 推論先のモデル一覧に ID がある | `routing.completions`、`ask` の結果 |
| `active_primary` がある | 常時候補のうち健全と判定された最初の経路 | 直近の決定は `last_route`。実際の対話は `routes` を確認 |
| `answered` | その経路で応答を生成できた | 個体のターン、評価、`history_saved` を確認 |
| NAS の監視失敗 | 同期先を利用できない可能性 | `spool` の滞留量、マーカー、ローカルの空き容量 |

[プローブ](../crates/kamimusuhi-resident/src/probes.rs) の成功だけで、生成失敗からの回復は判定できません。[spool](../crates/kamimusuhi-resident/src/spool.rs) はローカルに記録してから NAS に配送します。再配送を考慮し、集計時には行の `id` で重複を除きます。ローカルディスク自体の異常は [09 診断と復旧](./09-operations.md) を参照してください。
