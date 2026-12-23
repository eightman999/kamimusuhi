# 08 画面とクライアント

[02 の手順](./02-quickstart.md)で resident を起動したら、同じマシンのブラウザで [会話画面](http://127.0.0.1:7860/) を開きます。一時デモの場合は起動時に表示された URL を使います。モデルやデータベースをブラウザへ移す必要はありません。

## 会話画面で最初に見る場所

1. **接続状態**を確認します。接続できていても、モデルがまだ返答していないことがあります。推論経路と直近の応答状況を区別して表示します。
2. 初期の会話名は `local-user` です。左の一覧で別の会話に移れます。選択中の会話と下書きはタブごとに独立しています。同じタブで会話を切り替えても下書きは残ります。再読み込みやタブを閉じる操作では消えます。
3. メッセージを送り、返信と保存状態を確認します。履歴の取得が遅れても、受信済みの返答は画面に残ります。送信中に同じ文を重ねて送りません。
4. [管理画面](http://127.0.0.1:7860/admin)では、タスク、推論に使った経路、記憶とその根拠を確認できます。ポートを変更した場合は接続先の末尾に `/admin` を付けます。

| 表示や症状 | 操作 |
|---|---|
| 接続が切れた | 起動状況、URL、認証を確認。下書きと結果不明の送信を区別する |
| 受付記録を保存できない | 実行前に止まっている。保存先の空き容量、権限、状態を確認する |
| 受付済みで結果が分からない | 履歴を更新し、[タスクボード](./07-tasks-tools.md)で同じ ID を調べる |
| [履歴未保存の表示例](./images/history-warning.png) | タブを閉じる前に返信と ID を手元に控える。「コピー」が使えないときは本文を選択する。再送すると同じ処理が重複する可能性がある |
| 一部の履歴を読めない | 表示内容は全件を保証しない。[診断と復旧](./09-operations.md)で保存先を確認する |

[Web 版の実装](../deploy/resident/dashboard/index.html)は resident に組み込まれます。接続設定に入力したトークンはブラウザの `localStorage` に残ります。共有端末では保存しないでください。信頼する接続先のオリジンを確認し、直接開くローカル版では API の接続先を空欄にできます。

## 同じ会話を別の画面で開く

同じ resident と `subject` を使うと、その個体の同じ会話をたどれます。会話名は先頭が半角英数字で、使える文字は半角英数字と `. _ -`、合計 64 文字までです。履歴横断用の `all` と `*` は通常の会話名に使いません。名前を分けても読み取り権限は分離されません。

以下のコマンドはそれぞれ単独で実行します。初回のビルドには時間がかかります。

```bash
BASE=http://127.0.0.1:7860
./target/debug/kamimusuhi chat --url "$BASE" --subject local-user
cargo run --locked -p kamimusuhi-tui -- --url "$BASE" --subject local-user --view chat
cargo run --locked -p kamimusuhi-desktop -- --url "$BASE" --subject local-user --view chat
```

| 入口 | 使い方 |
|---|---|
| [CLI](./03-api-reference.md) | `talk` で一往復。`chat` では `/status`、`/approvals`、`/quit` が使える。`ask` はモデルの経路を調べる |
| [TUI](../crates/kamimusuhi-tui/src/main.rs) | Tab / Shift+Tab または F1〜F6 で対話、タスク、承認、状態、ツール、エージェントを切り替える。Ctrl+N で改行 |
| [デスクトップ](../crates/kamimusuhi-desktop/src/main.rs) | 既定は resident 接続。`--view memory` で記憶を開く。`--local` は[別のローカル試験環境](../docs/native-dialogue-gui.md)を使う |
| [Android](../android/README.md) | HTTPS のオリジン、トークン、会話 ID を設定。実機の `127.0.0.1` はその端末自身を指す |

CLI の `talk` と `chat`、TUI、デスクトップの resident 接続では、会話名を省略すると通常は環境変数 `USER` が使われます。Web 版と揃えるときは明示します。接続先も固定したいときは `--url` を使います。自動探索には `KAMIMUSUHI_URL` や `~/.config/kamimusuhi/nodes` が使われます。[接続先の選択と認証](../crates/kamimusuhi-resident/src/client.rs)も参照してください。

## Discord と Slack は任意の外部接続

両サービスともメッセージの受信と返信を伴います。ローカルデモでは起動しません。導入する場合は送信範囲、利用者、チャンネル、運用者の権限を先に決めてください。

- [Discord](../crates/kamimusuhi-discord/src/lib.rs) は [systemd の定義](../deploy/resident/kamimusuhi-discord.service)で Rust 版 `kamimusuhi-discord` を起動します。利用者、サーバー、チャンネルの制限に加え、公開チャンネルや能動発話の許可範囲を確認します。
- [Slack](../crates/kamimusuhi-slack/src/lib.rs) は [Socket Mode のサービス](../deploy/resident/kamimusuhi-slack.service)です。許可ユーザーと許可チャンネルをそれぞれ設定します。
- 通常は会話の相手や場所から識別子を作ります。`DISCORD_OPERATOR_SUBJECT` や `SLACK_OPERATOR_SUBJECT` で運用者の履歴を共用するときは、許可ユーザーを一人に限定します。共有チャンネルに私的な会話内容が流れないよう、接続前に経路を確認します。

[← 仕事の委譲と承認](./07-tasks-tools.md)　·　[Wiki](./README.md)　·　[診断と復旧 →](./09-operations.md)
