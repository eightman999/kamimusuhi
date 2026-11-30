![Banner](./.github/banner.svg)

# かみむすび / Kamimusuhi

**日本語（本ページ）** | [English](./README.en.md)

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
