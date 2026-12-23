![Kamimusuhi](./.github/banner.svg)

# かみむすび / Kamimusuhi

**日本語** · [English](./README.en.md) · [Wiki](./deepwiki/README.md) · [動かし方](./deepwiki/02-quickstart.md) · [API](./deepwiki/03-api-reference.md) · [V1 の確認項目](./deepwiki/11-v1-readiness.md)

## 3リポジトリ体制

| 役割 | リポジトリ | 担当 |
|---|---|---|
| **Core** | **Kamimusuhi**（このリポジトリ） | 個体・継続性カーネル・SQLite永続化・権限境界・最小ランタイム／常駐API（Rust） |
| **Experiment** | [Takamimusuhi](https://github.com/eightman999/Takamimusuhi) | 認知器官の23実験系統、負の結果・監査台帳、研究サーベイ |
| **Service** | [Amatsukaze](https://github.com/eightman999/Amatsukaze) | Kamimusuhi 上に載る常駐対話・コミュニティ小モデル統合・推論ゲートウェイ |

## 30 秒でわかるかみむすび

**プロセスを止めて、別のモデルにつなぎ直したとき、誰の、どの記憶が、何を根拠に残っているか。** かみむすびはこれを追跡するための、Rust と SQLite で作った実験的な対話システムです。ひと続きの ID、記録、変更の履歴を持つ主体を「個体」と呼びます。

たとえば「ほうじ茶が好き」と伝えます。個体は発言の出典を残し、記憶の変更案を検査します。別のプロセスが起動したとき、採用された関係の記録と、外部資料から検索した情報を区別して取り出せます。この例を次のデモで検証できます。

## 最初の 2 分

リポジトリのルートで、Rust を `rustup` で利用できる環境と Python 3.9 以降を用意します。[指定ツールチェーン](./rust-toolchain.toml) は Rust 1.92.0 です。初回の依存取得とビルドには別途時間がかかります。

```bash
python3 scripts/demo-local.py
```

デモが一時領域に個体を作り、次の二つを照合します。API キー、実モデル、別の端末は不要です。

1. **記憶の引き継ぎ**　模擬資源 A から B へ切り替えても、同じ個体 ID、保存済みの変更、関係の証拠、Library の資料を参照できる。
2. **対話の再開**　常駐サービスを再起動しても、同じ会話には根拠付きの履歴が入り、別の会話には混ざらない。推論先はこのリクエストに含まれる履歴だけを検査する固定応答サーバーです。

最後に `PASS  Temporary local demo complete.` と表示されたら正常終了です。一時データは終了時に片付けます。画面を触る場合は `python3 scripts/demo-local.py --interactive` を実行し、表示された URL を開きます。終了は Ctrl+C です。

## 目的から選ぶ

| やりたいこと | 入口 | 確かめる点 |
|---|---|---|
| 自分の PC で個体と話す | [ローカルモデルの接続](./deepwiki/02-quickstart.md) | `setup` で新規作成し、`doctor` で事前確認。再開時は同じ設定で `serve` |
| アプリから使う | [HTTP と CLI](./deepwiki/03-api-reference.md) | `ask` はモデルへの問い合わせ、`talk` は個体との一往復 |
| 何を覚えたか調べる | [記憶と出典](./deepwiki/05-individual.md) | 原証拠、対話履歴、長期記憶、自己メモ、外部資料の違い |
| 応答が返らない、履歴が見えない | [診断と復旧](./deepwiki/09-operations.md) | 保存先を保全し、受付・生成・保存のどこで止まったかを確認 |
| 研究・実装に参加する | [全体図](./deepwiki/01-overview.md) · [検証手順](./deepwiki/11-v1-readiness.md) | `bash scripts/ci-local.sh` でローカル CI を再現 |

## どこまで動くか

現在のワークスペースは **0.1.0** です。V1 に向けた最初の検証対象を、1 台での作成、対話、記録、再起動、復旧に絞っています。

| 段階 | 対象 | 根拠 |
|---|---|---|
| 自動検証 | 個体と更新履歴の復元、書き手の排他、根拠付き記憶、Library、ローカル HTTP 対話 | [継続性の実装](./crates/kamimusuhi-store-sqlite/src) · [再現デモ](./scripts/demo-local.py) |
| 実装あり・条件別に検証 | 実モデルの応答品質、複数ノード、承認付きツール、自己モデル更新、睡眠・夢の処理、外部サービスとの接続 | [個体の仕組み](./deepwiki/05-individual.md) · [タスクと承認](./deepwiki/07-tasks-tools.md) · [接続面](./deepwiki/08-surfaces.md) |
| 研究目標 | 長期の自律性、継続的な重み更新、多様な感覚・発話の統合 | [仕様](./spec.md) · [研究資料](./docs/README.md) |

モデルや送信先を変えると、個体の構成に関する再確認が必要になる場合があります。`subject` は会話を区別する名前です。ノードの操作権限を分離する機能はありません。初回はループバック限定で使い、個人情報を入力する前に [送信先と認証の境界](./deepwiki/04-resident.md) を確認してください。

## 設計と資料

- [日本語仕様](./spec.md) · [English specification](./spec.en.md) · [Architecture](./architecture.md)
- [日本語の設計解説と開発履歴](./docs/README-full.md) · [最初の継続性実験](./docs/implementation/phase-1-implementation-result.md) · [検証記録](./docs/verification)
- [常設ノードの構成資料](./deploy/resident/README.md) · [研究ノート索引](./docs/README.md)

名前は『古事記』の神産巣日神に由来します。知識や計算を外部から借りながら、ひとつの個体の経験と権限の系譜を保つことが研究の軸です。

[MIT License](./LICENSE) · [適用範囲](./LICENSING.md) · [第三者の権利表示](./THIRD_PARTY_NOTICES.md) · [Sponsor @eightman999](https://github.com/sponsors/eightman999)
