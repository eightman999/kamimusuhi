# 06 ノードを増やす

[単一ノードでの起動](./02-quickstart.md)には、ここで説明する設定は不要です。別のマシンで推論やファイル参照を行いたいときは、相手の resident を `peers` に登録します。**同じ個体の SQLite を複数台で同時に開かないでください。** 処理の委譲と、別の個体への発話は異なる操作です。

| 目的 | 入口 | 確認するもの |
|---|---|---|
| どの処理を頼めるか調べる | `GET /capabilities` | `node_id`、`mode`、`capabilities` |
| 到達性を調べる | `GET /health`、手元の `GET /status` | 接続先のノード名と、直近のプローブ結果 |
| 型付き処理を依頼する | `POST /task` | 返った `task_id` で `GET /task/<id>` を引く |
| 別の個体に話しかける | `POST /v1/intercom` | 送信待ち、配送結果、相手の応答を別々に確認する |
| 調査やコード変更を依頼する | [外部エージェント](./07-tasks-tools.md) | 実行先、課金、権限、成果物の審査 |

## peers の設定と到達性

以下は設定の一部です。`.invalid` は例示用の無効なドメインです。信頼する接続先と通信経路を確認し、別名は必ず同じノードを指すようにします。

```json
{
  "peers": [
    {
      "id": "compute",
      "role": "cognition",
      "url": "https://compute.example.invalid",
      "alt_urls": ["https://compute-alt.example.invalid"],
      "capabilities": ["llm.generate"],
      "priority": 100
    }
  ]
}
```

[ヘルスチェック](../crates/kamimusuhi-resident/src/probes.rs)は `url` と `alt_urls` を並行して調べます。最初の成功から最大 150 ms の猶予を取り、応答した候補のうち所要時間の短い経路を記録します。接続先の列挙順では固定されません。未到達の間は設定に書いた能力を参照でき、到達後は [ノードの能力宣言](../crates/kamimusuhi-resident/src/capabilities.rs)を使います。

共有 bearer トークンだけでは、保有者のうち誰が送ったのかを区別できません。Intercom では `peers[].token_env` に相手別の秘密を入れた環境変数の名前を指定すると、手紙に付けた認証コードを受信時に照合します。両端で対応する秘密を設定してください。指定した環境変数が空の場合や照合に失敗した場合は拒否します。省略すると従来どおり送信元の申告を信頼します。プローブの成功だけでは認証付きの操作やモデルの生成は確認できません。

## ノード間で処理を委譲する

`POST /task` の本文例です。疎通確認でも委譲記録が残ります。

```json
{
  "task_id": "local-probe-001",
  "type": "node.ping",
  "requires": ["node.ping"],
  "payload": {},
  "wait_ms": 1000
}
```

- `task_id` は同じ仕事の再照会に使えます。同じ ID の再提出は既存の記録を返すため、**別の仕事には新しい ID** を使ってください。`wait_ms` を過ぎても実行が続く場合があります。`talk` に同じ再送保証はありません。
- 自動選択で `node.*` と `state.*` は自ノードを対象にします。ほかの処理では `continuity`（Light）は能力のある健全な相手を優先し、Heavy は自ノードでの処理を優先します。`target_node` を指定すると自分か、指定した既知の相手が対象になります。
- 依頼先の能力が不足している場合は 422、送信キューが満杯なら 429、委譲機能が利用できなければ 503 です。候補が一時的に不通なら `retry_pending` 等を確認します。`POST /v1/delegations` の `retry` や `cancel` は状態を変更します。
- キューは `current_state/delegations.sqlite` にあります。依頼の本文や結果を含むため、バックアップも非公開で扱います。既定値はワーカー 2、再試行を含む試行上限 6、間隔 15 秒、ポーリング 1.5 秒、既定タイムアウト 120 秒、キュー上限 256 件です。

[通信の型](../crates/kamimusuhi-node/src/lib.rs)と[委譲先の決定・実行](../crates/kamimusuhi-resident/src/delegation.rs)を参照してください。予約された型がすべて実行可能とは限りません。

## Intercom（姉妹個体どうしの会話）

別々の個体を持つノードがメッセージをやり取りします。通常は相手に直接送ります。[通信の実装](../crates/kamimusuhi-resident/src/intercom.rs)と[設計](../docs/implementation/intercom.md)も参照してください。

```mermaid
sequenceDiagram
    participant A as Node A (送り側)
    participant B as Node B (受け側)
    participant R as relay (任意)
    A->>A: outbox enqueue (current_state/intercom.json)
    A->>B: POST /v1/intercom (直接配送)
    alt 直接届かない
        A->>R: POST /v1/send (relay 設定時のみ)
        B->>R: POST /v1/inbox (poll_secs 周期)
        B->>R: POST /v1/ack
    end
    B->>B: 検証 + seen で冪等受理 → inbound
    B->>B: dialogue::talk(subject="sister-<from>")
```

### 手紙の状態を追う

`kamimusuhi intercom status` でキューを見て、`kamimusuhi intercom show <会話ID>` で送信待ちを調べます。詳しい経過は `spool/conversations/intercom/<ノード名>/` にあります。手紙の `id`、会話の `conversation`、受信側の対話の `task_id` を区別します。

| 記録・応答 | 読み方 |
|---|---|
| `queued` | 送信ノードが手紙を保存。まだ相手の受付は確認できない |
| `sent` | `via:direct` は相手が受理済み。`via:relay` は中継先が受付番号を返した段階 |
| `received` | 受信ノードが保存。直近 1,024 件の ID は重複を除き、再到着には `dedup:true` を返す |
| `answered` | 個体が応答。`history_saved` は結果の記録、`forwarded` は自動返信のキュー ID。`forward_error` も確認する |
| `turn_failed` | 個体の応答を取得できなかった。`task_id` で受付と実行状況を確認する |
| `dead` | 配送の試行上限、明示的な拒否、または再起動を繰り返した手紙。原因と方向を確認する |

`accepted:false` でも `dedup:true` なら既に受理しています。それ以外の明示的な拒否を、中継先へ転送してやり直すことはありません。`5xx` で `dispatched:false` を確認できた対話だけを 1 回再試行します。**受信ノード自体が処理中に落ちた場合**は別です。未決着の手紙を再起動後に再配達し、中断の注記を付けます。開始は最大 3 回です。個体の記録やツールの副作用が重複する可能性があります。

### 本文と返信の制限

- `body` の通信上限は 32 KiB です。受信時には送信元、会話 ID、注意文を付けた入力全体が [対話の上限](./03-api-reference.md)の 8,192 バイトに収まり、`sister-<送信ノード名>` が有効な会話名になることも検査します。長文は要点を絞ってください。
- 個体が `peer_say` を呼ぶと返信を送ります。`intercom open <peer> <turns>` で自動返信を許可した会話では、残り回数 `auto_left` と中継回数の上限 `max_hops` を確認します。応答に `[end]` だけの行を入れると会話が閉じます。
- `per_peer_daily_limit` は相手ごとの 1 日の送信上限です。既定は UTC の日付ごとに 200 件で、操作者とツールの共通枠です。`sisters` では `peers` に登録した ID に表示名を付けられます。
- 受信待ちは 256 件、送信待ちは 512 件までです。満杯のときは新しい受付を止めます。`storage` が `ready` 以外なら[保存先の診断](./09-operations.md)を優先してください。終了操作で `closed` と `sent:false` が同時に返る場合、会話は閉じていますが最後の本文は送信待ちに入りませんでした。

## 中継サービスを使う場合

[relay](../relay/README.md) は直接通信できないときに使える任意のメールボックスです。Cloudflare Worker と Durable Object で動作します。**中継サービスが本文を読める構成です。** 本文の取り扱いを許可できる場合だけ有効にします。

| 操作 | 確認する応答 |
|---|---|
| `POST /v1/send` | 受信側のメールボックスに付いた連番 `seq` |
| `POST /v1/inbox` | `after` より後の `messages`。連番の昇順を確認してから取り込む |
| `POST /v1/ack` | `upto` まで削除したことを示す `ok:true` |
| `GET /health` | 中継サービスの稼働状態 |

メールボックスは受信ノードごとに分かれ、保持は最長 7 日、最大 512 件です。Worker の `RELAY_TOKEN` と resident の `relay.token_env`（既定 `KAMIMUSUHI_RELAY_TOKEN`）を対応させます。受信処理が保存に失敗した項目より先へ受領確認を進めません。`current_state/intercom.json` の `relay_cursor` は最後に確認した位置です。

## 外部との通信範囲

直接配送と委譲は私設ネットワーク内に限定できます。`GET /metrics` も他ホストからの取得には認証が必要です。relay、LLM の接続先、外部エージェント、MCP の通信範囲は個別に決まります。[推論設定](./04-resident.md)と各実行先を点検してください。

[← 記憶と出典](./05-individual.md)　·　[Wiki](./README.md)　·　[仕事の委譲と承認 →](./07-tasks-tools.md)
