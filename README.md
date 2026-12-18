![Banner](./.github/banner.svg)

# かみむすび / Kamimusuhi

[澪の3Dステージと制作ツール](./scripts/mio_humanoit/README.md)

**日本語（本ページ）** | [English](./README.en.md)

## 30 秒でわかるかみむすび / 30-second overview

**かみむすび（Kamimusuhi）は、モデルやハードウェアが交換されても同じ個体として続く、永続・分散型の人工認知アーキテクチャです。**

普通の LLM エージェント / ChatGPT ラッパーと違う点:

- **個体は context の外に居る。** セッション・プロセス・モデル・端末が変わっても、同じ `individual_id` と canonical head が復元されます。
- **正本は原証拠、要約は派生。** 記憶・関係・Library は由来と domain を保った typed proposal → Mutation Policy → Continuity Kernel の atomic commit で更新され、要約や索引は再生成可能な下流表現です。
- **認知資源は借りるが、委譲は記録する。** 外部 LLM / 検索 / ツール / peer node の結果は `EXTERNAL_RESOURCE_RESULT` として由来付きで workspace に入り、個体の信念や自伝へ自動昇格しません。

### 実装状況（2026-11 時点）

> 「実装済み」は Rust crate と自動テストで確認できる範囲だけを指します。実モデルの応答品質や fleet の自律性を保証するものではありません。

| 区分 | 範囲 | 根拠 (crates / tests) |
|---|---|---|
| **Implemented** | canonical continuity（single writer / writer fencing / atomic activation / restart 復元）、evidence・episodic/relationship memory、provenance 付き Library、domain separation、deterministic cognitive resource router（privacy / cost guard）、TLS adapter、resident の OpenAI 互換 API・対話・peer 委譲・MCP / 承認・K-CORE 監督、Commitment Engine、Task Plane、intercom、CLI / TUI / Desktop / Discord / Slack 接続面 | `kamimusuhi-core`、`kamimusuhi-store-sqlite`、`kamimusuhi-resource-http`、`kamimusuhi-resident`、`kamimusuhi-runtime` と各 `tests/`（例: `crates/kamimusuhi-store-sqlite/tests/continuity_activation.rs`、`crates/kamimusuhi-resource-http/tests/tls_provider.rs`、`crates/kamimusuhi-resident/tests/node_delegation.rs`） |
| **Experimental / in progress** | Persona Core の実モデル境界評価、K-Nerve / 学習器官（H0/R0/S0/T0/O0 は Shadow のみ）、C0 replay / activation gate、idle cognition / 背景自律、computational embodiment テレメトリ、承認付きコード自己改善、複数ノード fleet 運用 | `kamimusuhi-persona-http`、`crates/kamimusuhi-runtime/src/{organs,c0,idle_cognition,self_improvement}.rs`、`crates/kamimusuhi-runtime/tests/{c0_lane,idle_cognition_cli,self_improvement}.rs`、`docs/implementation/experimental-organ-integration.md`、`deploy/resident/README.md` |
| **Planned / research direction** | Persona Core の学習・重み更新、sleep/dream の consolidation、self domain の mutation、retention/deletion の強制、音声 / 感覚 / アクチュエータ、K-Edge / K-Core の認知階層としての実装（現在は K-CORE supervisor のみ）、multi-writer / split-brain 耐性、完全な自律性・人工生命 | `spec.md`、`architecture.md`、`docs/implementation/phase-1-implementation-result.md` の Known limits、`docs/` の研究記録（未実装） |

最小の確認コマンド:

```bash
cargo test --workspace   # workspace 全体のテスト（CI と同じ）
kamimusuhi status        # 稼働中 resident の健全性: 0=healthy / 1=degraded / 2=unreachable
```

`kamimusuhi status` には常設ノード上の resident（設定と認証トークン）が必要です。fleet の構成は [`deploy/resident/README.md`](./deploy/resident/README.md) を参照してください。

**かみむすび（Kamimusuhi）**は、ひとつのモデルに閉じず、必要な感覚器・認知器官・計算資源を複数の計算機へ配置できる、**永続・発達する人工認知個体 / 情報空間上の人工生命体**を作るための実験的アーキテクチャです。

目標は「長い system prompt を持つチャットボット」ではありません。セッション、モデル、端末、推論基盤が変わっても、**同じ個体としての自己・履歴・関係・権限系譜を継続できるシステム**を作ります。

名称は『古事記』の造化三神の一柱、**神産巣日神（カミムスヒノカミ）**に由来し、生成・結び・継続的な形成をプロジェクトの比喩として用いています。

> **知識は外にあってよい。計算も外にあってよい。強い推論さえ借りてよい。だが「誰が続いているのか」だけは外部サービス任せにしない。**

## 何を作ろうとしているのか

かみむすびは、次の要素をひとつの監査可能な個体へ束ねることを狙います。

- 持続する自己モデルと自伝的履歴
- 人ごとに分離された関係モデルと共有履歴
- 外部文書・Web・コード・DBからなる Library
- ローカル/外部 LLM、検索、コード実行などの認知資源
- 反射、背景認知、作業空間、可変深度の熟考
- 睡眠・再生・統合・忘却・夢に相当するオフライン処理
- 視覚・聴覚・触覚・環境・機械テレメトリを束ねる人工感覚系
- 発話、割り込み、相槌、韻律を含む音声運動系
- 複数端末・複数計算機へ配置できる感覚器・認知器官・計算資源
- 自分が現在どの計算資源上で動いているかを把握する computational embodiment
- モデルやハードウェアが交換されても追跡可能な一つの continuity lineage

個々の要素に先行研究はあります。かみむすびの研究上の中心は、それらを**一つの発達する個体として、由来・権限・系譜を壊さずに結合できるか**です。

## 📖 詳細ドキュメント / Full documentation

この README は要約版です。詳細仕様・履歴・実験記録などの全文は [docs/README-full.md](docs/README-full.md) に移動しました。

- [何を作ろうとしているのか](docs/README-full.md#何を作ろうとしているのか)
- [基本命題](docs/README-full.md#基本命題)
- [現在の全体像](docs/README-full.md#現在の全体像)
- [「一個体、多数の認知面」](docs/README-full.md#一個体多数の認知面)
- [正典の証拠と「記憶」を分ける](docs/README-full.md#正典の証拠と記憶を分ける)
- [メモリは一つの DB ではない](docs/README-full.md#メモリは一つの-db-ではない)
- [Persona Core](docs/README-full.md#persona-core)
- [反射・背景認知・熟考](docs/README-full.md#反射背景認知熟考)
- [人工感覚系と発話](docs/README-full.md#人工感覚系と発話)
- [Computational Embodiment](docs/README-full.md#computational-embodiment)
- [実装方針](docs/README-full.md#実装方針)
- [分散構成と個体境界](docs/README-full.md#分散構成と個体境界)
- [実行・副作用も状態機械として扱う](docs/README-full.md#実行副作用も状態機械として扱う)
- [科学的な節度](docs/README-full.md#科学的な節度)
- [設計原則](docs/README-full.md#設計原則)
- [v0.1: 最初に証明すること](docs/README-full.md#v01-最初に証明すること)
- [v0.1 demo を動かす](docs/README-full.md#v01-demo-を動かす)
- [現在の状態](docs/README-full.md#現在の状態)
- [License](docs/README-full.md#license)
- [コード自己改善とWeb操作](docs/README-full.md#コード自己改善とweb操作)

---

**Sponsor:** If this project is useful to you, consider [sponsoring @eightman999](https://github.com/sponsors/eightman999).
