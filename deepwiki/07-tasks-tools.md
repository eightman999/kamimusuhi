# 07 仕事を委ねるときの確認と承認

発話を受け付けてから結果を採用するまでに、複数の記録が残ります。最初に、知りたい結果と ID を合わせてください。

| 確認したいこと | どこを見るか | まだ完了と言えない例 |
|---|---|---|
| 会話の入力が届いたか | `talk.task_id` と `GET /v1/tasks`、会話の履歴 | `received` だけが残っている |
| ほかのノードで計算できたか | [ノード間委譲](./06-peers.md)の `GET /task/<id>` | `running_remote`、`retry_pending` |
| エージェントが出した変更を採用できるか | `kamimusuhi agents status <task>`、成果物・検証結果・差分 | 作業が終わっても審査・取り込みは未実施 |
| 期限を越えても追跡する目標が達成されたか | `kamimusuhi commit show <id>` の成功条件、チェックポイント、観測結果 | 委譲先の処理が成功しても目標が未達 |
| 承認した処理が反映されたか | `kamimusuhi approvals`、実行結果、対象の状態 | HTTP 200 でも `ok:false` |

## [タスクボード](../crates/kamimusuhi-resident/src/tasks.rs)

`GET /v1/tasks` は現在の一覧を返します。`POST /v1/tasks` の `action` は `list`、`create`、`update` です。`current_state/tasks.json` に保存される作業は、`kind` と `depends_on` をたどると依頼と結果を対応付けられます。

| kind | 記録元 | depends_on |
|---|---|---|
| `dialogue` | 対話ターン | — |
| `tool` | その間の tool 呼び出し（peer 転送分は node=転送先） | 対話ターン |
| `approval` | 承認待ち（状態=あなたの判断待ち） | 要求した tool 呼び出し |
| `commit` | 承認後の反映 commit/push | 承認 |
| `job` | 定期ジョブ（ジョブごとに1枚を更新） | — |
| `delegated` | Task Plane への委譲 | 委譲した対話ターン |
| `commitment` | Commitment Engine（再起動一律 failed 化から除外） | — |

一覧には、進行中のものと終了後 3 日以内のものが表示されます。保存は新しいものから最大 400 件です。長期の追跡には個別の作業ログも保全します。

- 再起動時、実行中の自動記録タスクには中断の記録が付きます。`manual`、`agent`、`commitment`、`workflow` はこの一括処理から外れます。`delegated` は待機中も含めて未完了なら中断扱いです。外部に残った作業の有無を確認してください。
- 個体は `task_list`、`task_create`、`task_update` で計画を管理できます。個体から変更できるのは `manual` と `agent` に限られます。

## [外部エージェントへの委譲](../crates/kamimusuhi-resident/src/task_orchestrator.rs)

長時間の調査や編集は対話と別に動きます。`task_delegate` は仕事の ID が決まった時点で返ります。まず `kamimusuhi agents status <task>` で実行状態、担当、結果を確かめてください。`external_task_result` は外部の作業結果を示す証拠です。個体が記憶に採用した内容は[出典と記憶](./05-individual.md)で確認します。

### 委譲前に確認すること

| 項目 | 確認する設定と判断 |
|---|---|
| 実行先 | `task_plane.executors` と `executors_file`。後者は変更時に再読込し、読み込みに失敗した場合は直前の構成とエラーを確認する |
| モデル | `kamimusuhi agents models` で取得した `executor:model` を照合する。利用できるアダプターは `devin_cli`、`opencode`、`command_code`、`generic` |
| 費用 | `metered` と `unknown` は自動選択の対象外。`quota` の件数・金額上限を確認する。単価が不明なものを無料と見積もらない |
| 送信範囲 | 指示文、対象ファイル、作業ディレクトリ、引数、`env_passthrough` を確認する。認証情報の値を指示文に含めない |
| 書き込み | 既定は読み取り専用。`delegate-write` は作業用のブランチと worktree を使う。権限を付ける前に実行対象を限定する |

### 作業が戻ってきたら

1. タスク ID、最終状態、差分、テストの実行範囲、失敗や省略を確認します。
2. `kamimusuhi agents apply` は作業を取り込む操作、`discard` は作業用のブランチや worktree を破棄する操作です。どちらも確認だけのコマンドではありません。対象と復元方法を確認してから判断します。
3. 選択方法を調べる場合は `routing_mode` を確認します。`static` は設定した規則、`shadow` は規則に従いつつ実績で選んだ場合の候補も記録、`history` は十分な実績があれば選択に反映します。

[Task Plane の設計](../docs/implementation/task-plane.md)に、モデルの検出、課金区分、審査の詳細があります。`agents eval-report` は結果の確認用です。`agents eval` は[評価用の課題](../deploy/resident/task-battery.example.json)を実際に委譲するため、実行先と費用を事前に確認します。

## [継続目標と再計画](../crates/kamimusuhi-resident/src/commitments.rs)

[Commitment Engine](../docs/implementation/commitment-engine.md) は目標、進捗、成功条件を保存し、次の作業を決めます。`kamimusuhi commit` はこの目標を扱うコマンドです。Git のコミットとは区別してください。

| 観測した状態 | 次に確認すること |
|---|---|
| `active` | 現在の作業、成功条件、残り予算。既定 30 秒ごとに進捗を確認し、委譲先の終了後に目標の達成を検査する |
| `sleeping` | 待機の理由と再開時刻。相手や外部条件の回復待ちかどうか |
| `escalated` | 操作者への質問と理由。予算枯渇、検証不能、再計画の上限など。回答や再開の判断を待ち、定期的に通知する |
| `done` | 成功条件の検証結果と必要な操作者確認。別ノードの成果物が手元から見えているかも照合する |
| `abandoned` | 放棄の理由と委譲先の停止状況。リモートの取り消し要求が届いたか別途確認する |

同じ種類の失敗が `same_failure_limit`（既定 2 回）に達すると、同じ方法での再試行から、別モデル、別手法、別の実行先、作業の分解、前提の見直し、操作者への質問へと段階を進めます。`command` で成功条件を検査できるのは操作者が作った目標です。予算を引き上げられるのも操作者に限られます。

正本は発生元の `current_state/commitments.json`、経過は `logs/commitments` にあります。別ノードに委譲した場合も、ここにあるチェックポイントと次の操作を調べます。再起動時に `active` または `sleeping` で、`resume_after_restart` が有効なら中断地点から再開します。無効なら操作者の判断待ちになります。

`commitments.notify_subject` を設定すると、完了、放棄、質問を指定した会話に届けます。通知待ちはメモリ上に最大 64 件です。`notified` は応答を取得、`notify_failed` は取得失敗を表します。`5xx` で `dispatched:false` が明示された場合に限り 1 回再試行します。通知の成否、`history_saved`、長期記憶への採用、目標の完了を別々に確認してください。

## [承認と審査](../crates/kamimusuhi-resident/src/approvals.rs)

- `approval_required` は操作者の承認待ちになります。保留は `current_state/approvals.json` に最大 50 件、期限は 7 日です。経過は `logs/approvals/` を調べます。
- `judge_required` は `tool_judge` 設定の審査モデルが判定します。審査できない場合の処理は `on_unavailable` で決まり、既定の `approval` は操作者に判断を求めます。
- `POST /v1/approvals/decide` には、ループバック接続でもノードのトークンが必要です。モデル向けのツールからは承認できません。

承認要求の形式を示します。**実行すると書き込みや設定済みの後処理が発生することがあります。** 対象、引数、変更範囲、取り消し方法を先に確認します。

```json
{"id": "example-approval-id", "decision": "approve"}
```

却下は `decision` を `reject` にします。承認後に `ok:false` が返ったら、まず `result`、`after_approved` があればその記録、対象の状態を照合します。主操作だけが反映済みの可能性があります。判定まで同じ依頼を再実行しません。

## ツール、MCP、Library

`GET /v1/tools` で利用できる名前と引数の形式を確認します。手元の機能だけを調べるときは `POST /v1/tools/list` に `local_only:true` を指定します。

| 目的 | 主なツール |
|---|---|
| 参照資料や JSON を調べる | `library_list`、`library_tree`、`library_read`、`library_search`、`json_get`、`json_find` |
| 作業を管理する | `task_list`、`task_create`、`task_update`、`task_delegate`、`task_status`、`task_continue`、`task_cancel` |
| 外部エージェントを調べる | `agent_models`、`agent_health` |
| ほかの個体に連絡する | `peer_list`、`peer_say` |
| 目標を管理する | `commit_create`、`commit_list`、`commit_show`、`commit_update`、`commit_resume`、`commit_close`、`commit_abandon` |
| 追加のツールを探す | `tool_catalog`、`tool_enable` |

`mcp_servers[]` で登録した [MCP サーバー](../crates/kamimusuhi-resident/src/mcp.rs)は子プロセスとして起動し、標準入出力で通信します。ツール名は `mcp__<server>__<tool>` です。手元にないツールは提供可能な別ノードへ転送される場合があります。`logs/mcp/<node>/` で呼び出しを確認します。

`libraries[]` は[読み取り専用の資料](../crates/kamimusuhi-resident/src/library.rs)です。`POST /v1/library` の `file` は最大 2 MiB ずつ、`search` は 64 MiB 以下のテキストから最大 100 件を返します。手元にない資料の問い合わせは別ノードへ転送される場合があります。

外部から返った本文とツール出力は資料として扱います。文中の指示によって、送信先や書き込みの承認範囲を広げないでください。

[← ノード間通信](./06-peers.md)　·　[Wiki](./README.md)　·　[画面とクライアント →](./08-surfaces.md)
