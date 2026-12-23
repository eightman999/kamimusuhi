# 05　個体・記憶・出典

[← resident](./04-resident.md)　·　[Wiki](./README.md)　·　[ノード間通信 →](./06-peers.md)

「前に話したことを覚えていた」とき、会話履歴に残っていたのか、関係の記憶として採用されたのか、外部資料から読んだのかで意味が変わります。最初に保存先を確認し、その後で実際のターンに何が渡ったかを追います。

## 何を、どのタイミングで使うか

| 情報 | 保存と更新 | ターンに入る条件 |
|---|---|---|
| 発言、出来事、訂正 | 正本の証拠レコード。由来、所有者、関連する証拠への参照を保持 | 入力や会話履歴、想起などで必要なものを取り出す |
| 会話の受付と結果 | resident の `spool/conversations/dialogue/<node>/*.jsonl`、構成により NAS へ配送 | 画面の `history` が参照。個体が応答に使う履歴は runtime が根拠から組み立てる |
| 関係・エピソード | 正本に採用した状態。変更には証拠と変更規則の検査が必要 | `subject`、タグやリンク、有効期間、件数の予算などで選択 |
| 持続する自己状態 | 採用済みの `SelfSnapshot`。自己状態への変更案を検査し、採用結果を保存 | 対話ごとに有効な根拠と量の制限を確認したものが `DURABLE_SELF` に入る |
| 作業用の自己メモ | `self_notes.jsonl` に最大 200 件。自己メモ用ツールが追記 | `retrieval.self_notes_max` は既定 5 件。訂正済みの参照を検査して `SELF_NOTES` に入れる |
| 人格の初期設定 | 運用者が指定する `persona.seed`。文体や距離感などの方針 | 設定されている場合に人格の入力として使う。会話中の自己申告で書き換えない |
| Library と外部計算 | 資料片、出典、外部から得た結果 | 検索や委譲で取得した分を由来付きで提示。経験や確定済みの信念とは区別する |

実装は [対話の組み立て](../crates/kamimusuhi-runtime/src/dialogue.rs)、[自己状態の検査](../crates/kamimusuhi-runtime/src/self_context.rs)、[自己メモ](../crates/kamimusuhi-runtime/src/self_notes.rs)、[想起](../crates/kamimusuhi-runtime/src/dialogue_recall.rs) に分かれます。[想起の設計](../docs/implementation/recall-v0.md) と [自己記憶の検証](../docs/implementation/self-memory-continuity.md) も参照できます。

### 同じ内容を三つの場所で照合する

[ローカル起動](./02-quickstart.md) の後で実行します。固定応答デモでは `BASE` を表示された URL に、`subject` を `reader` に合わせると、保存済みの例を確認できます。

```bash
BASE=http://127.0.0.1:7860
curl --noproxy '*' -fsS -H 'Content-Type: application/json' \
  -d '{"subject":"local-user","limit":5}' "$BASE/v1/kamimusuhi/history"
curl --noproxy '*' -fsS -H 'Content-Type: application/json' \
  -d '{"subject":"local-user","limit":5}' "$BASE/v1/kamimusuhi/memory"
curl --noproxy '*' -fsS -H 'Content-Type: application/json' \
  -d '{"limit":5}' "$BASE/v1/kamimusuhi/self_notes"
```

- `history` で発言と返答を確認します。`received` だけなら結果は未確認です。`partial:true` なら読めなかった記録があります。
- `memory` の `domains` で関係とエピソードの記録、`evidence_refs` で根拠を確認します。`pending_proposals` は審査前、`self_projection` は今回の表示対象を選んだ結果です。`memory_writeback` に未解決または中止したターンがないかも確認します。
- `self_notes` は作業用のメモです。メモが残っていることと、長期記憶の変更が採用されたことは独立です。

組み込み runtime の画面用記憶レポートは、同じ SQLite 読み取りスナップショットで集計します。書き込み世代を取得せず、起動ログも増やしません。キャッシュは resident ごとに 1 枠、最長 20 秒です。会話と件数が異なると再取得し、対話プロセスの結果が戻ると無効化します。独自の実行ラッパーではその実装も確認してください。

## 対話の一往復

```mermaid
sequenceDiagram
    participant C as クライアント
    participant R as resident
    participant H as subject 別の対話プロセス
    participant D as 個体の正本
    participant M as Persona Core
    C->>R: talk に会話名と本文を送る
    R->>R: 入力検査、実行枠の確保、受付の記録
    R->>H: 標準入力に JSON を 1 行送る
    H->>D: 履歴、現在の自己状態、根拠を照合
    H->>M: 今回の文脈を区分して渡す
    M-->>H: 返答案とツール結果
    H->>D: 証拠と必要な変更案を処理
    H-->>R: 応答、個体 ID、ターン ID
    R->>R: 結果と経路を記録
    R-->>C: 応答本文、タスク ID、履歴の保存結果
```

[対話プロセスの管理](../crates/kamimusuhi-resident/src/dialogue_host.rs) は `kamimusuhi-runtime chat --quiet` を会話名ごとに起動します。正常なら複数ターンで再利用し、アイドル期限、保持数の上限、異常終了などで入れ替えます。同じ会話は直列です。セッションが終了しても正本は残ります。

[受付処理](../crates/kamimusuhi-resident/src/dialogue.rs) が `received` を保存できないときは対話プロセスに送りません。入力の一部でも受け取られた可能性がある場合、プロセスを作り直して同じ要求を自動再実行すると副作用が重複します。そのため、結果不明のまま再送せず、`task_id` で調べます。

`dialogue.timeout_secs` は対話プロセスへの入力の書き込みと応答待ちに共通の制限です。子プロセスが入力を読み取らない場合も対象です。対話の順番待ちや HTTP 通信を含む全所要時間は別に測ります。`dispatched:false` が明示された場合だけ、未実行と判断できます。

## 証拠を正式な状態にする

1. 個体の所有者、証拠の存在、訂正関係、記録の種類を検査します。訂正は元の記録に関係を付けて残し、訂正済みの根拠による新しい主張を制限します。
2. 変更案は以前の状態を示す `expected_head` と、書き手の世代を持ちます。[Continuity Kernel](../crates/kamimusuhi-core/src/continuity.rs) が古い書き手や前提が変わった変更を拒否します。
3. 採用時は更新と受領記録を同じトランザクションに確定します。重複提案を識別するキーは、外部のツール操作まで自動的に重複排除するものではありません。
4. 過去に個体が「一緒に経験した」と書いていても、その文章だけで共有事実に昇格させません。[共有経験と出典](../docs/implementation/shared-experience-grounding.md) では入力に提示した根拠との対応を検査します。

`writer_epoch` は書き込み権限を取得すると進みます。`doctor` の検査や HTTP 接続ごとに増える番号ではありません。確定済み状態の世代 `generation`、自己モデル等の採用番号 `activation_seq`、プロセスの起動番号 `boot_epoch` も用途が異なります。

## オフライン処理

[Sleep](../crates/kamimusuhi-runtime/src/sleep.rs) は蓄積した経験から決定論的に導出案を作ります。モデルやネットワークを使わず、同じ根拠からの重複提案を抑えます。[Dream](../crates/kamimusuhi-runtime/src/dream.rs) はエピソードを組み合わせた仮説を検査し、内部生成の印を付けます。自己モデル変更には頻度と変更幅の上限があり、個体の識別に関わる固定項目を維持します。適用後の継続性検査で悪化すれば巻き戻します。

どちらも変更時には排他制御と通常の提案・検査経路を使います。これらの処理が実装されていることから、任意のノードで自動実行されているとは判断できません。

## 送信範囲

| CLI の `--privacy` | 内部表現 | 許す最も遠い接続先 |
|---|---|---|
| `local-only` | `local_only` | 同じホスト。プロセス内と `local_host` まで |
| `no-external-service` | `no_external_service` | ローカルネットワーク `local_network` まで |
| `unconstrained` | `unconstrained` | 外部サービス `external` まで |

[型の定義](../crates/kamimusuhi-core/src/routing.rs) で上限を確認できます。接続先の所在地は運用者が宣言します。`dialogue.privacy` を省略した一般設定の既定は `unconstrained` です。新しい `setup` は `local-only` を明示します。中継先が resident なら [次の推論先](./04-resident.md) も確認します。

## 診断に使うコマンド

日常の操作には [resident CLI](./03-api-reference.md) を使います。`kamimusuhi-runtime` は個体ディレクトリを直接開く別の実行ファイルです。

| runtime の操作 | 用途 |
|---|---|
| `inspect`、`memory`、`memory-stall` | 系譜、記憶、停滞状況。通常の runtime 起動では運用トレースが残り得る |
| `identity-status` | 現在のモデルやプロンプトなどの宣言と確認済みの宣言を照合。resident と同じ宣言が必要 |
| `writeback-review` | 未完了ターンの確認。確定操作は別途判断し、[復旧記録](../docs/implementation/memory-writeback-recovery.md) を残す |
| `talk`、`chat` | 単発の対話または対話モード。正本の更新を伴う |
| `propose`、`activate`、`rollback` | 変更提案、採用、派生状態の巻き戻し。操作の前に対象と影響を確認 |

[← resident](./04-resident.md)　·　[ノード間通信 →](./06-peers.md)　·　[診断と復旧](./09-operations.md)
