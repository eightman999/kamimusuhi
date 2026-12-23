# 11 V1 の確認項目

ここでは **1 台の PC で個体を作り、対話し、停止と復元を経ても出典を追えること** を最初の配布範囲として評価します。これはリリース判断のための提案です。現在のパッケージ版は `0.1.0` で、V1 の公開宣言はしていません。

[2026-12-18 の検証記録](../docs/verification/v1-local-2026-12-18.md) に、実行した条件と観測値をまとめています。

## 既存環境から試す場合の変更点

既存の個体には `setup` を使いません。[停止とバックアップ](./09-operations.md)を済ませ、元の保存先と混ざらない環境で `doctor --config <設定ファイル> --json` を実行します。`doctor` は読み取り専用です。古いスキーマを移行する機能はありません。新しい版で開いたデータをそのまま旧版へ戻せるとは限らないため、旧版の実行ファイルと停止時点のデータを一組で保全します。

| 影響を受ける使い方 | 更新前に確認すること |
|---|---|
| ブラウザやプロキシを別のポートで動かす | 同じ端末でも別オリジンのブラウザからはトークンが必要。認証を省略するローカル構成では resident の URL を直接開く |
| 推論先を要求ごとに選ぶ | `private_by_default:true` のとき、本文の `kamimusuhi_private:false` や経路指定で許可先が増えない。選択できなくなった経路は[送信条件](./04-resident.md)を点検する |
| 既存のクライアントから対話する | [HTTP と CLI](./03-api-reference.md)に合わせ、JSON オブジェクト、会話名、本文の UTF-8 バイト数を確認する。`all` は横断履歴用 |
| 障害時に再送する | 結果不明のときは `task_id` を照合する。`history_saved:false` でも応答は生成済み。`partial:true` の履歴は一部欠けている |
| 自動化で承認や通知を処理する | `approve` で実行失敗なら終了 1。目標通知の失敗は `notify_failed`。個体間通信では `intercom.storage` と受信側の応答も確認する |

## ローカルで再現する

macOS / Linux、Rust 1.92.0、Python 3.9 以降、Bash を想定しています。初回は Rust と依存パッケージの取得が必要になることがあります。ループバックでの待受ができる環境を使います。

```bash
bash scripts/ci-local.sh
```

[ローカル CI](../scripts/ci-local.sh) は [GitHub Actions](../.github/workflows/ci.yml) と同じ入口です。どの検査で失敗したかは `==>` で始まる見出しから分かります。

| 段階 | 合格の目安 |
|---|---|
| [文書](../scripts/check-docs.py) | ローカルリンクと見出し、Wiki 索引、JSON とシェルの構文、[HTTP と CLI の一覧](./03-api-reference.md)が実装と一致する。外部リンクの応答やコマンドの副作用は検査しない |
| 整形・静的検査 | `cargo fmt --all -- --check` と全ターゲット・全機能の Clippy が成功 |
| バイナリと[一時デモ](../scripts/demo-local.py) | 個体の復元、二重作成と重複起動の拒否、設定差分の検出、モデルプロキシ、個体の返答、停止後の復元と会話の分離を確認 |
| ワークスペース | `cargo test --locked --workspace` の失敗が 0。無視されたテストは別途確認 |
| 依存境界 | `kamimusuhi-core` の通常依存にストレージや HTTP クライアントなど指定の禁止依存がない |

文書だけなら `python3 scripts/check-docs.py`、対話と復元だけなら `python3 scripts/demo-local.py` で確認できます。[文書検査のテスト](../scripts/test_check_docs.py)では、手元のページを書き換えずにリンク切れ、構文エラー、重複や廃止済みの項目を検出できるかを調べます。

## 追加試験

### ブラウザで送信と障害表示を確認する

Python の Playwright と対応する Chromium を利用できる環境で実行します。インストール済みの Google Chrome を使う場合は、次のように指定します。Playwright 管理の Chromium を使う場合、環境変数の指定を外します。

```bash
KAMIMUSUHI_BROWSER_CHANNEL=chrome python3 scripts/demo-local.py --ui
```

[ブラウザの検査](../scripts/check_local_ui.py) は、実際の resident と模擬モデルで送信し、ブラウザ内で通信エラーや保存失敗を再現します。PC 幅とスマホ幅で送信先、二重送信、下書き、接続回復、未保存の返答、管理画面を確認します。これは実機試験とは区別します。操作を自分で追うには `--interactive` を使います。

### 長時間の対話と再現性を確認する

```bash
KAMIMUSUHI_SOAK_TURNS=1000 cargo test --locked -p kamimusuhi-runtime \
  --test dialogue_soak -- --ignored --nocapture
cargo test --locked -p kamimusuhi-runtime --lib -- --ignored --test-threads=2
```

[連続対話試験](../crates/kamimusuhi-runtime/tests/dialogue_soak.rs) は模擬モデルへ遅延、拒否、障害を意図的に入れます。応答数とエラー数、二重出力、処理の残留、試行に対応する記録、メモリ増加量、制限時間を調べます。固定シードでもタイミングにより数値は変動します。モデルの回答品質や本番での応答時間は測れません。

2 本目は通常省略される進化実験の再現性テストです。[プロバイダーの強制停止試験](../crates/kamimusuhi-runtime/tests/provider_hard_timeout.rs) の `isolated_process_scenario` は親テストが起動する補助プロセス用です。単独実行の対象には含めません。

## 正式版にする前に残る判断

| 項目 | 追加で必要な証拠 |
|---|---|
| 初回導入 | 配布対象 OS ごとに新しい環境でビルドまたは配布物から起動でき、既存データを上書きしない |
| 実モデルでの継続性 | 接続先と版を固定し、同じ事実、訂正後の事実、別の会話、根拠のない質問を試す。証拠 ID と実際の返答を照合し、誤った断定を記録する |
| 障害と復旧 | 旧版からの移行、失敗時の復元、同時書き込みと異常停止を、実データから隔離した代表的なコピーで検証する |
| 送信範囲 | 使うモデル、ツール、プロキシ、通知先の各経路を点検し、非公開入力の送信先を確認。課金不明の経路は無料とみなさない |
| 操作と配布 | 対象クライアントで対話、復旧、承認結果を確認。サポート対象、既知の制約、バージョン、更新・復元手順、権利表示を確定する |

外部サービス、複数ノード、Android 等を配布対象に加える場合は、その環境ごとに確認記録を分けます。本番での試験、公開、バージョン変更はこの確認手順では行いません。

[← FIO と比較する](./10-fio.md)　·　[Wiki](./README.md)　·　[ローカルで動かす →](./02-quickstart.md)
