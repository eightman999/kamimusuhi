![Banner](./.github/banner.svg)

# かみむすび / Kamimusuhi

**日本語（本ページ）** | [English](./README.en.md) | [澪の 3D ステージと制作ツール](./scripts/mio_humanoit/README.md)

> **知識は外にあってよい。計算も外にあってよい。強い推論さえ借りてよい。だが「誰が続いているのか」だけは外部サービス任せにしない。**

**かみむすび（Kamimusuhi）**は、モデルやハードウェアを交換しても同じ個体として継続する、**永続・分散型の人工認知アーキテクチャ**です。名称は『古事記』の造化三神の一柱・**神産巣日神（カミムスヒノカミ）**に由来します。

## 従来の LLM エージェントとの違い

- **個体は context の外にいる** — セッション・プロセス・モデル・端末が変わっても、同じ `individual_id` と canonical head が復元されます。
- **正本は原証拠、要約は派生** — 記憶・関係・Library は由来と domain を保った `typed proposal → Mutation Policy → Continuity Kernel` の atomic commit で更新されます。要約や索引は再生成可能な下流表現です。
- **認知資源は借りるが、委譲は記録する** — 外部 LLM・検索・ツール・peer node の結果は `EXTERNAL_RESOURCE_RESULT` として由来付きで workspace に入り、個体の信念や自伝へ自動昇格しません。

## 実装状況（2026-11 時点）

> 「実装済み」は Rust crate と自動テストで確認できる範囲のみを指します。実モデルの応答品質や fleet の自律性は保証対象外です。

| 区分 | 範囲 | 根拠（crates / tests / docs） |
| --- | --- | --- |
| **Implemented** | canonical continuity（single writer / writer fencing / atomic activation / restart 復元）、evidence・episodic/relationship memory、provenance 付き Library、domain separation、deterministic cognitive resource router（privacy / cost guard）、TLS adapter、resident の OpenAI 互換 API・対話・peer 委譲・MCP / 承認・K-CORE 監督、Commitment Engine、Task Plane、intercom、CLI / TUI / Desktop / Discord / Slack 接続面 | `kamimusuhi-core`、`kamimusuhi-store-sqlite`、`kamimusuhi-resource-http`、`kamimusuhi-resident`、`kamimusuhi-runtime` と各 `tests/`（例: `crates/kamimusuhi-store-sqlite/tests/continuity_activation.rs`、`crates/kamimusuhi-resource-http/tests/tls_provider.rs`、`crates/kamimusuhi-resident/tests/node_delegation.rs`） |
| **Experimental / in progress** | Persona Core の実モデル境界評価、K-Nerve / 学習器官（H0/R0/S0/T0/O0 は Shadow のみ）、C0 replay / activation gate、idle cognition / 背景自律、computational embodiment テレメトリ、承認付きコード自己改善、複数ノード fleet 運用 | `kamimusuhi-persona-http`、`kamimusuhi-runtime/src/{organs,c0,idle_cognition,self_improvement}.rs`、`kamimusuhi-runtime/tests/{c0_lane,idle_cognition_cli,self_improvement}.rs`、`docs/implementation/experimental-organ-integration.md`、`deploy/resident/README.md` |
| **Planned / research direction** | Persona Core の学習・重み更新、sleep/dream の consolidation、self domain の mutation、retention/deletion の強制、音声・感覚・アクチュエータ、K-Edge / K-CORE の認知階層としての実装（現在は supervisor のみ）、multi-writer / split-brain 耐性、完全な自律性・人工生命 | `spec.md`、`architecture.md`、`docs/implementation/phase-1-implementation-result.md` の Known limits、`docs/` の研究記録（未実装） |

## クイックスタート

```bash
cargo test --workspace   # workspace 全体のテスト（CI と同一）
kamimusuhi status        # 稼働中 resident の健全性確認（0=healthy / 1=degraded / 2=unreachable）
```

`kamimusuhi status` には常設ノード上の resident（設定と認証トークン）が必要です。fleet 構成は [`deploy/resident/README.md`](./deploy/resident/README.md) を参照してください。

## 研究上の狙い

長い system prompt を持つチャットボットではなく、次の要素を**由来・権限・系譜を壊さずに一つの発達する個体へ統合する**ことを目指しています。

- 持続する自己モデルと自伝的履歴／人ごとに分離された関係モデル
- 外部文書・Web・コード・DB からなる Library と、ローカル・外部 LLM や検索などの認知資源
- 反射・背景認知・作業空間・可変深度の熟考、および睡眠・再生・統合・忘却・夢に相当するオフライン処理
- 複数端末へ配置できる人工感覚系・音声運動系・認知器官と、自身の稼働計算資源を把握する computational embodiment
- モデルやハードウェア交換を跨いで追跡可能な continuity lineage

## 詳細ドキュメント

本ページは要約版です。詳細仕様・履歴・実験記録の全文は [docs/README-full.md](docs/README-full.md) にまとめています。

| 分野 | セクション |
| --- | --- |
| 概要・思想 | [何を作ろうとしているのか](docs/README-full.md#何を作ろうとしているのか) · [基本命題](docs/README-full.md#基本命題) · [現在の全体像](docs/README-full.md#現在の全体像) · [「一個体、多数の認知面」](docs/README-full.md#一個体多数の認知面) |
| 記憶・認知 | [正典の証拠と「記憶」を分ける](docs/README-full.md#正典の証拠と記憶を分ける) · [メモリは一つの DB ではない](docs/README-full.md#メモリは一つの-db-ではない) · [Persona Core](docs/README-full.md#persona-core) · [反射・背景認知・熟考](docs/README-full.md#反射背景認知熟考) |
| 身体・分散 | [人工感覚系と発話](docs/README-full.md#人工感覚系と発話) · [Computational Embodiment](docs/README-full.md#computational-embodiment) · [分散構成と個体境界](docs/README-full.md#分散構成と個体境界) · [実行・副作用も状態機械として扱う](docs/README-full.md#実行副作用も状態機械として扱う) |
| 方針・原則 | [実装方針](docs/README-full.md#実装方針) · [科学的な節度](docs/README-full.md#科学的な節度) · [設計原則](docs/README-full.md#設計原則) · [コード自己改善と Web 操作](docs/README-full.md#コード自己改善とweb操作) |
| 検証・状況 | [v0.1: 最初に証明すること](docs/README-full.md#v01-最初に証明すること) · [v0.1 demo を動かす](docs/README-full.md#v01-demo-を動かす) · [現在の状態](docs/README-full.md#現在の状態) · [License](docs/README-full.md#license) |

---

**Sponsor:** If this project is useful to you, consider [sponsoring @eightman999](https://github.com/sponsors/eightman999).
