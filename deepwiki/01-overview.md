# 01　個体はどこにいるのか

[Wiki](./README.md) / 全体図　·　[次はローカル起動 →](./02-quickstart.md)

「昨日の会話を再開する」には、どの個体を開くか、誰との会話か、どの記録を根拠にできるかを決める必要があります。かみむすびはこの三つを別々に記録します。

| 確認したいこと | 主な識別子 | 再起動時に見る点 |
|---|---|---|
| 同じ個体か | `individual_id` と `root_commit_id` | どちらも同じ。復元失敗時に新しい個体を作らない |
| どこまで確定したか | `head.commit_id` と `generation` | 最後に確定した更新を復元。新たな更新があれば先へ進む |
| 誰が書き込めるか | `writer_epoch` | 権限を引き継ぐと進む。古い書き手からの更新を拒否する |
| どの会話か | `subject`、`session_id`、`turn_id` | 同じ `subject` から必要な履歴を再構成。セッションやターンは新しくなり得る |
| 入力がどこまで届いたか | `task_id` | resident の受付と結果を突き合わせる。受付だけなら結果は未確認 |
| 何が根拠か | `evidence_id`、`evidence_refs` | 元の発言、資料、訂正の関係をたどる |

## 一往復の流れ

```mermaid
flowchart TD
    UI["画面・CLI・連携アプリ"] -->|"talk / subject"| R["resident"]
    R -->|"受付・結果 / task_id"| J["対話ジャーナル"]
    R -->|"subject ごとに再利用"| H["runtime の対話プロセス"]
    H -->|"履歴・想起・自己状態"| W["今回の入力を組み立てる"]
    L["Library の資料"] --> W
    W --> P["Persona Core"]
    P -->|"モデル要求"| G["resident の推論経路選択"]
    A["ask / モデルへの問い合わせ"] --> G
    G --> T["設定された推論先"]
    H -->|"根拠付き変更案"| K["変更規則・Continuity Kernel"]
    K -->|"採用された変更"| S[("SQLite にある正本")]
    S -->|"次のターンへ"| H
```

これは [ローカル構成](./02-quickstart.md) の主要経路です。ブラウザで送ったメッセージは `talk` に入り、個体が応答を作ります。`ask` は推論経路の切り分けに使えます。`ask` が成功した段階では、個体の ID、記憶、履歴の保存は未確認です。

### 「ほうじ茶が好き」を例にする

1. 発言の原文と由来に対して証拠 ID を割り当てます。
2. 最初の継続性デモでは、関係の変更案が採用されます。記録は発言への参照を持ちます。
3. 別プロセスで別の模擬資源を使い、同じ記録と出典、Library の同じ資料片を回収できるか検査します。
4. 通常の対話で何が長期記憶になるかは、提案と採用の結果によります。画面の会話履歴と採用済みの記憶は別に調べられます。

## ソースをたどる

| 調べる層 | 実装 | 最初に見る動作 |
|---|---|---|
| 更新規則 | [core](../crates/kamimusuhi-core/src) ・ [SQLite](../crates/kamimusuhi-store-sqlite/src) | 証拠、個体、更新位置、書き手の検査 |
| 個体の復元と対話 | [runtime](../crates/kamimusuhi-runtime/src/runtime.rs) ・ [dialogue](../crates/kamimusuhi-runtime/src/dialogue.rs) | 起動時に個体を復元し、今回の文脈を作る |
| HTTP とモデル接続 | [resident](../crates/kamimusuhi-resident/src/server.rs) ・ [persona-http](../crates/kamimusuhi-persona-http/src) ・ [resource-http](../crates/kamimusuhi-resource-http/src) | 受付、送信範囲、推論の成否、費用 |
| ノード間通信と計測 | [node](../crates/kamimusuhi-node/src) ・ [monitoring](../crates/kamimusuhi-monitoring/src) | 委譲の進行、状態、計測値 |
| 操作面 | [ブラウザ](../deploy/resident/dashboard) ・ [desktop](../crates/kamimusuhi-desktop) ・ [TUI](../crates/kamimusuhi-tui) ・ [Android](../android) | 同じ API をどの会話名で呼ぶか |
| 外部接続 | [Slack](../crates/kamimusuhi-slack) ・ [Discord](../crates/kamimusuhi-discord) ・ [computer-mcp](../crates/kamimusuhi-computer-mcp) | 接続先、権限、操作の承認 |
| 検証 | [testkit](../crates/kamimusuhi-testkit) ・ [デモ](../scripts/demo-local.py) ・ [評価](../evaluation) | 固定条件で再現できることと実環境の差 |

## 1 台から複数台へ

`setup` の構成では、個体の保存先もモデルも同じ端末です。別のノードに計算を頼む場合も、どこがその個体の正本を持つかを決めておきます。別の ID を持つ個体との通信、計算の委譲、同じ個体の引き継ぎでは、保存する記録と必要な権限が異なります。

[複数台の設計](./06-peers.md) · [仕様](../spec.md) · [アーキテクチャ](../architecture.md) · [実装の確認範囲](./11-v1-readiness.md)
