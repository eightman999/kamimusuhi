# かみむすび / Kamimusuhi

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

## 基本命題

通常の LLM は、次のものを同じ重みや同じコンテキストへ押し込みがちです。

かみむすびでは分離します。

```text
自己 / Persona          私は誰か、何を重視するか
経験 / Episode         私に何が起きたか
関係 / Relationship    特定の相手と何を共有してきたか
外部知識 / Library      文書・Web・DB・コードが何を述べるか
認知資源 / Resources    検索、計算、ローカル/外部モデル等
作業空間 / Workspace    今この認知エピソードで何を使うか
表現 / Action           最終的に何を言い、何をするか
```

その結果、Persona Core は世界百科事典である必要がありません。長期的には、**自己/他者区別、社会認知、対話、認識論、記憶利用、道具利用、委譲、統合、人格一貫性**を厚くし、変わりやすい事実や高価な専門推論は外部化します。

```text
外に置きやすいもの
  現在ニュース / API仕様 / 長尾知識 / 大規模検索 / 専門計算

個体の中核に持たせたいもの
  self / other / evidence / belief / memory / relation / delegation
  values / temperament / dialogue / uncertainty / integration
```

## 現在の全体像

```text
                   人 / 世界 / 情報空間
                           │
                認証された感覚・操作 Surface
                           │
            Peripheral processing / Event Bus
                           │
                ┌──────────▼──────────┐
                │ K-Nerve (experimental)│
                │ reflex / salience /   │
                │ temporal control      │
                └──────────┬──────────┘
                           │ wake / route / interrupt
          ┌────────────────┼────────────────┐
          │                │                │
       K-Edge           K-Core           K-Deep
   即応・常駐・近傍     統合・記憶・熟考     長時間研究・高計算量
          │                │                │
          └────────────────┼────────────────┘
                           │
                    Continuity Kernel
             authoritative head / lineage / commit
                           │
              Canonical Self History / Evidence
                           │
        self / episode / relationship / body / commitments
                           │
                    Persona Core Model
                           │
                     Global Workspace
             ┌─────────────┼─────────────┐
             │             │             │
          Background    Deliberation    Memory
             │             │             │
             └─────────────┼─────────────┘
                           │
                 Cognitive Action Router
          ┌────────┬───────┼────────┬──────────┐
          │        │       │        │          │
        Search    Code   Local LLM  Tools   Frontier LLM
          └────────┴───────┼────────┴──────────┘
                           │
                     result integration
                           │
                    speech / action
                           │
                       proposals
                           │
                 Mutation / Activation Gate
                           │
                    canonical commit
```

`K-Nerve` は現在の研究上の仮称であり、人格や正典状態を所有しません。LIF/SNN、学習論理回路、LUT、FSM、小型モデルなどを比較し、**高頻度で意味コストの低い制御を LLM の外へ逃がせるか**を検証する層です。

## 「一個体、多数の認知面」

かみむすびはパラメータ数で定義されません。

`K-Edge` / `K-Core` / `K-Deep` はモデルサイズではなく**実行役割**です。将来 `K1B` や `K20B` のようなモデル名を使っても、それ自体を認知階層とはみなしません。

実効的な認知能力は **Cognitive Budget** として考えます。

- resident model capacity
- test-time / active compute
- recurrent deliberation depth
- working-memory budget
- durable-memory reach
- retrieval bandwidth
- 利用可能な tool / sensor / actuator
- local / external model access
- latency / energy / monetary budget
- network / privacy constraints

小さい常駐モデルでも、再帰的熟考、長期記憶、検索、コード実行、専門モデルへの委譲を持てば、大きな孤立モデルより広い実効認知範囲を持ち得ます。

## 正典の証拠と「記憶」を分ける

最近の永続エージェント実装から得た重要な教訓は、**要約を履歴の真実にしないこと**です。

かみむすびでは概念的に次を区別します。

```text
Canonical Evidence / Self History
  原記録・イベント・発話・実行結果・由来
          │
          ├── verbatim session
          ├── episodic summary
          ├── relationship synthesis
          ├── autobiographical narrative
          ├── retrieval index
          └── prompt/workspace rendering
```

下段は再生成可能な**派生表現**です。要約や索引が壊れても、証拠が残っていれば再構築できる設計を優先します。

また次のものを同一視しません。

```text
内部で考えたこと     != 実際に発話したこと
発話したこと         != 相手が確認したこと
確認したこと         != 外部操作を実行したこと
実行を開始したこと   != 成功したこと
外部モデルの回答     != 自分の記憶・信念
夢・反実仮想         != 実際の経験
検索で得た文書       != 自分自身の属性
```

## メモリは一つの DB ではない

最低限、次の領域を分けます。

```text
session        現在の短期状態
canonical      原証拠・履歴
episodic       個別経験
self           自己モデル・価値・特性
relationship   人ごとの関係・共有履歴
semantic       経験から抽象化したスキーマ
library        外部資料・出典
procedural     再利用可能な行動・技能
reflection     内的考察・仮説（事実とは別）
```

「当時何が起きたか」と「今それをどう解釈するか」も分けます。思い出した結果、解釈が変わっても、過去の証拠を破壊的に書き換えません。

永続状態への変更は、原則として次の境界を通ります。

```text
observation / reflection / dream / tool / model
                     │
                     ▼
                 typed proposal
                     │
                     ▼
                Mutation Policy
        reject / quarantine / defer / accept
                     │
                     ▼
                Continuity Kernel
          predecessor / authority check
                     │
                     ▼
                 atomic commit
```

## Persona Core

長期目標には **Kamimusuhi-native Persona Core Model** を含みます。

単なるキャラクター LoRA や文体フィルタではなく、特に次を学習する中核モデルを想定しています。

- self / other distinction
- dialogue / pragmatics / social cognition
- Theory-of-Mind-like inference と common ground
- value / temperament / persona prior
- observation / inference / evidence / belief の区別
- uncertainty と confidence calibration
- autobiographical / relationship memory の利用
- tool use と model delegation
- 外部推論結果の批判的統合
- 自分の能力・身体・資源制約の理解
- 継続する個体としての表現

`novllm` は Persona Core の基盤系譜候補ですが、v0.1 では専用モデルを必須にしません。まず provider-neutral な契約を通常モデルで再現し、継続性と権限境界をテストします。

## 反射・背景認知・熟考

すべての刺激を高価な LLM 推論へ送る設計は採りません。

- **Reflex / K-Nerve** — 割り込み、危険、簡単な反応、覚醒、salience、routing
- **Background cognition** — novelty、contradiction、memory activation、social signal、resource health
- **Global Workspace** — 現在重要な情報を出典付きで統合する限定領域
- **Deliberation** — 必要に応じて深さを増やす熟考、検索、コード、専門モデルへの委譲
- **Default cognition** — 外部入力がなくても未解決事項や関係・自己状態を限定的に処理
- **Sleep / Dream** — replay、consolidation、schema induction、forgetting、hypothesis generation

背景処理は**鮮度**を持ちます。処理が遅れて古くなった観測を、無制限に後から適用することは避けます。

夢や内的仮説は提案を作れますが、それ自体を外界の証拠にはしません。

## 人工感覚系と発話

かみむすびの身体は一つのロボット筐体に限定しません。

カメラ、マイク、画面、アクセシビリティツリー、IMU、温湿度、機械状態、ネットワーク状態などを**分散した感覚器**として扱い、高帯域の生データは可能な限り末端で圧縮し、中央には時刻・出典付きの sensory event を流します。

発話も `text -> TTS` の後付けではなく、運動・社会制御として扱います。

- communicative intention
- utterance planning
- prosody
- streaming speech
- turn taking
- interruption / cancellation
- backchannel
- auditory self-monitoring

相槌のような短い反応は K-Edge/K-Nerve で処理し得ますが、**意味上の同意や約束を反射で捏造してはいけない**という境界を置きます。

## Computational Embodiment

かみむすびにとって、CPU/GPU、RAM、ストレージ、ネットワーク、推論モデル、API quota は単なる裏方ではなく、現在の能力を決める**計算身体**です。

そこで、実測テレメトリから機械的に生成する `Embodiment State` を想定します。

```text
どの node で動いているか
どのモデルが実際に推論したか
local / remote のどちらか
TTFT / throughput / error rate
memory / VRAM / thermal pressure
ネットワーク帯域・遅延
利用不能な organ / resource
```

これは自己申告の文章ではなく、実際の runtime owner から導出される現在状態です。

さらに、低遅延、local-first、冗長な continuity storage などへの**Infrastructure Preference**を自己状態側で別管理し、計測値と好みを混同しません。

## 実装方針

かみむすびは一言語に統一することを目標にしません。

現時点の仮説は次です。

- latency-critical な常駐 nervous-system path は Rust/C++ 等の native runtime を許容
- llama.cpp / MLX / SQLite / DSP / GPU kernel など既存 native backend を積極利用
- Python は研究、学習、評価、offline cognition、provider/tool adapter に残す
- 1イベントごとのプロセス起動を避け、long-lived process と粗い FFI/IPC を優先
- ASM/SIMD 化は profiler で必要性が出た leaf kernel に限定

「Python を C に書き換えれば速い」ではなく、**hot path と model-bound path を分けて測定する**のが原則です。

## 分散構成と個体境界

Kamimusuhi では、**器官や計算資源の分散**と、**個体そのものの複製**を分けます。

カメラ、センサー、検索、GPU、LLM、worker などを複数端末へ配置しても、それらが bounded な organ / resource として一つの個体へ結果を返す限り、それは個体の複製ではありません。

一方、canonical self-state を読み書きし、自律的に判断・発話・commit できる完全な runtime を複数ノードへコピーして同時に活動させる場合、それらを「分散した同じ一人」とは扱いません。**独立して活動可能になった時点で、別 `individual_id` / continuity root を持つ個体、または明示的な fork として扱います。**

同一個体として許すのは、旧 runtime を停止・fence したうえで新 runtime へ authority を移す **migration / handoff** と、まだ発話・commit 権限を持たない inert な standby です。

Continuity Kernel は少なくとも次を担います。

- individual ごとの canonical head / lineage
- expected predecessor の検証
- stale writer の拒否
- atomic activation
- active writer / migration boundary の検証
- accidental split-brain の検出と拒否
- migration checkpoint
- audit / recovery metadata

ネットワーク分断などで独立した branch が活動を始めた場合、後から履歴を混ぜて「実はずっと一人だった」ことにはしません。quarantine して、どの lineage を継続するかを明示するか、別個体として fork します。

## 実行・副作用も状態機械として扱う

長期稼働エージェントでは「頼まれた」「確認した」「実行した」「結果を届けた」を文章から推測すると壊れます。

外部副作用を伴う仕事は、少なくとも概念的に次を分けます。

```text
REQUESTED
AUTHORIZED / CONFIRMED
QUEUED
EXECUTING
SUCCEEDED | FAILED | UNKNOWN
RESULT_DELIVERED
```

クラッシュ後に成功したか不明なら `SUCCEEDED` と決めつけず `UNKNOWN` を保持します。可能な処理には idempotency key、provider receipt、outbox/transactional delivery を使います。

## 科学的な節度

かみむすびは明示的な自己モデルを持ち、一人称で自己を参照し得ます。

しかし、自己モデル、持続性、社会性、身体モデルを実装したことをもって、**現象的意識、人間同等の主観、法的・道徳的人格を証明したとは主張しません**。それらは別の科学・哲学上の問いです。

## 設計原則

1. **Identity is not a prompt.** 自己は system prompt ではなく、状態・モデル傾向・履歴・系譜の組合せである。
2. **Canonical evidence outranks summaries.** 要約・索引・自己紹介文は原証拠より下位の派生表現である。
3. **Persona is not the library.** 自己、経験、他者、外部資料を混ぜない。
4. **Models are organs, not owners.** モデル交換だけで個体を消去・複製しない。
5. **Parameter count is not cognition.** 実効能力は記憶、再帰、道具、外部資源、遅延を含む。
6. **Most events should not require deep thought.** 反射・背景・末端処理で認知コストを守る。
7. **Thought is not speech; speech is not execution.** 内的処理、発話、確認、副作用、配送を型で分ける。
8. **Dreams propose; evidence disposes.** 夢やシミュレーションは証拠ではない。
9. **Mutation requires lineage.** 永続変更には由来、前状態、revision を持たせる。
10. **Forgetting is a feature.** decay、compression、supersession、archive、deletion を区別する。
11. **Distribution requires one continuity protocol.** 並列認知を許しても authoritative self-state を無自覚に fork させない。
12. **External intelligence is allowed.** 強い外部モデルを使うことは「カンニング」ではなく、由来付きの認知資源利用として設計する。
13. **Present state should be mechanically grounded.** ハードウェア、実行状態、タスク状態を自己申告の文章で二重管理しない。
14. **Local-first where practical.** identity と autobiography は operator-controlled infrastructure に保持可能であることを重視する。

## v0.1: 最初に証明すること

最初の実装は人工生命全体を一度に作りません。

v0.1 の狙いは **continuity slice** です。

1. self / episodic / relationship / library / raw evidence を分離する
2. provider-neutral な認知パスで会話を一往復する
3. 原セッションを保存し、直接書込みではなく typed memory proposal を生成する
4. Mutation Policy と authoritative predecessor を通して commit する
5. 外部 Library artifact を別経路で保存する
6. runtime を完全終了する
7. 新しい process/session で再起動する
8. 同一 lineage の identity と必要な記憶を復元する
9. 外部知識は Library 経由で再取得する
10. どの証拠・記憶・model/tool・proposal・commit が使われたか trace を出す

これに合格して初めて、Persona Core、K-Nerve、常時背景認知、sleep/dream、voice、multi-device embodiment を積み上げます。

## v0.1 demo を動かす

上の continuity slice は実装済みで、clean checkout から再現できます。

```bash
./scripts/demo-v0.1.sh
```

これは **別プロセス2つを順番に** 1つの runtime directory に対して走らせる、再開 / handoff のデモです。process B に渡すのはディレクトリのパスだけで、会話ログも prompt buffer も共有メモリも渡しません。process A と B を独立個体として同時稼働させるものではなく、B が canonical state から同じ lineage を再開し、認知資源を差し替えたうえで応答します。

個別に実行する場合:

```bash
cargo run -p kamimusuhi-runtime -- init            --dir .local/demo --resource fake-a --seed 1
cargo run -p kamimusuhi-runtime -- demo-continuity --dir .local/demo --phase first  --resource fake-a --seed 10
cargo run -p kamimusuhi-runtime -- demo-continuity --dir .local/demo --phase resume --resource fake-b --seed 20
cargo run -p kamimusuhi-runtime -- inspect         --dir .local/demo
```

`inspect` は read-only で、writer epoch を取得せず canonical row を一切変更しません。operational trace は `.local/demo/trace.jsonl` に JSONL で出力され、canonical audit（DB 内）とは別物です。

### APIでテキスト会話する

```bash
export KAMIMUSUHI_API_BASE_URL='https://your-provider.example/v1'
export KAMIMUSUHI_API_MODEL='your-model-name'
# APIキーを KAMIMUSUHI_API_KEY 環境変数へ設定してから:
./scripts/chat-api.sh
```

OpenAI互換APIへ接続して自由入力に返答し、同じ相手との最近の会話を再開後も参照します。稼働環境などの実測状態と会話原記録を別々に渡します。APIキーは環境変数から読み、設定に保存するのは変数名だけです。保存先は `.local/text-dialogue`、終了は `/quit` です。

MIO coordinatorのURL・実験ID・genome IDを後から設定すると、その個体の完了済み評価記録を読み取り、出典・時刻と一緒に発話APIへ渡せます。モデルの言語能力によって応答の正確さは変わります。実行中の神経状態のストリーム、発話の自律開始、音声出力は今後の段階です。設定、上限、検証結果は [Text dialogue v0](./docs/implementation/text-dialogue-v0.md) を参照してください。

### ネイティブ対話GUI

現在の実API構成はHAIのLLM-jp（primary）とQwenの2モデルです。LFMは生成対象から除外し、primaryと同じHAI presetは重複登録しません。環境変数は [会話側K-CORE + LLM + Jev](./docs/kcore_llm_jev.md) を参照してください。

画像の暗色・高密度パネルを視覚参考にした、Rust/eframe製のネイティブGUIを起動できます。Webサーバーは使わず、専用ワーカーが Runtime と DialogueSession を常駐保持します。

    # 外部送信なしのMock / local-only
    ./scripts/run-desktop.sh

    # Jev -> 全対象器官のrace開始 -> 匿名候補の品質判定（外部送信を明示）
    ./scripts/run-desktop.sh \
      --privacy unconstrained \
      --dir .local/desktop

常駐個体（Pi）と話す既定モードは、macOSアプリとしても起動できます。
`~/.config/kamimusuhi/nodes` と `node_token` を読むので、Finderから起動しても同じ接続先を使います。

    # target/macos/Kamimusuhi.app を作り、~/Applications へ配置
    ./scripts/build-macos-app.sh --install

画面にはチャット、会話用K-CORE state、追加LLM API登録、観測済み生成候補、Jevの根拠・帰属・依頼適合性評価と各遅延を表示します。`HAI_API_KEY` とJev設定をexportして起動すると、HAIの `qwen3.8-27b-uncensored` と `llm-jp-4-vl-9b` を自動登録します。追加APIはOpenAI-compatible `/chat/completions` として登録します。発話前のJev batchで発話可否・記憶の関連性・不足情報を判定した後、primaryを含む有効・privacy許可・必要な認証設定済みの全器官をrace開始します。最初の有効完了と10ms以内の同着1件までを匿名候補として品質判定し、ACCEPTなら遅い器官を待たずに返します。

選択は生成済み応答の品質を優先し、遅延・成功率は補助情報です。Jevへは `candidate-N` の匿名IDだけを渡し、provider名・model名は見せません。空の応答と16 KiB超の応答を除外し、有効な応答と実際の出典付き根拠を全文で評価します。RETRY/REJECTなら次の完了候補を判定し、全providerを使い切ってもACCEPTがなければ最初のRETRY候補だけを1回修復します。Jev自体が応答不能（timeout・通信・TLS・429や5xxのHTTP status）なら、そのターンはrule-based gateへdegradeして会話を継続し、障害codeをtraceへ残します。credential未設定・形式不正・無効なchoice・provider申告のfallback・明示的なREJECT/WAIT・429以外の4xx応答はこれまでどおりfail-closedで、自動ACCEPTやprimary選択で補いません。キー未設定時はMock互換のrule-based経路を使い、意味評価は未実施と明示します。実APIでの精度・速度改善は未検証です。

トレースにはrace停止までに受信したprimary・追加器官・retryのID、model、遅延、bytes、エラーと最終採用マークを表示します。race終了時に共有tokenで協調cancelし、遅れて完了した器官は `late_candidates` として観測用に記録します。送信時に前回のトレースを消し、失敗したターンでも生成レポートを表示します。レポートはターン終了後に届き、生成途中の進捗ではありません。`generation_latency_ms` はrace開始から採用または候補枯渇までのwall timeで、途中のJev判定を含み、`total_turn_latency_ms` はturn全体を含みます。GPU使用率・料金・tokens/sや実運用のスループットは示しません。詳細は [Native dialogue GUI](./docs/native-dialogue-gui.md) を参照してください。

実験成果は [研究catalog](./knowledge/experiment-findings.json) に結論・限界・出典の版を記録し、対話開始時にLibraryへ蓄積します。質問とMIOの状態に関連する最大4カードを想起し、失敗・失効・再評価待ちも保持します。最初の8カードと動作への反映、追加手順は [実験成果の反映 v0](./docs/implementation/research-integration-v0.md) を参照してください。

### 実モデルの Persona Core を試す

上の demo は決定的な fixture で動きます。実際のモデルに喋らせる場合:

```bash
# llama.cpp / Ollama / LM Studio など OpenAI-compatible endpoint を起動してから
./scripts/persona-smoke.sh http://127.0.0.1:11434/v1 llama3.2
```

Persona Core は「個体として喋るもの」、cognitive resource は「一つの subtask を委譲する先」で、別の名前空間です。runtime.json では `persona` と `resources` に分かれており、Persona backend が router の候補になることはありません。

モデルへは、section と JSON record で domain・authority・source/evidence refs・freshness を保った入力を渡します。`CURRENT_INPUT`、記憶、Library、外部結果に加え、`CONTINUITY_STATE` / `SESSION_WORKING_STATE` と turn/input の識別子も渡します。payload 内の改行や偽の見出しは JSON string に閉じ込めますが、これだけで **LLM の意味的な prompt injection や誤解釈を防げるとは主張しません**。永続状態への書込みは別の Mutation Policy / Continuity Kernel 境界です。

モデルに渡される prompt は section 付きです。`PERSONA_SEED` / `CURRENT_INPUT` / `RELATIONSHIP_MEMORY` / `LIBRARY_EVIDENCE` / `EXTERNAL_RESOURCE_RESULT` がそれぞれ何であるかを明示して渡すので、Library の文章や外部 resource の出力が「自分の記憶」や「事実」として混ざりません。token が必要な endpoint では、runtime.json の `persona.provider.auth_env` に**環境変数名**を書きます（値は書きません）。

### 仮人格 (Persona seed)

汎用モデルには「どう在るか」がありません。`persona.seed` は、operator が書いた傾向（口調、相手との距離、知らないときにどうするか）を明示的・交換可能な形で与える設定です。

```json
{ "persona": { "seed": { "seed": "v0" } } }
```

seed は memory でも durable self でも外部 material でもなく、専用の `PERSONA_SEED` section として渡されます。workspace からは生成できないので、Library や resource の出力が人格になることはありません。**モデルが「私はこういう人格だ」と言っても seed は変わりません** — seed の変更は operator による設定編集であって、canonical mutation ではありません。v0 の内容と根拠は [`docs/implementation/persona-seed-v0.md`](./docs/implementation/persona-seed-v0.md) を参照してください。経歴・年齢・好物のような作り話は意図的に入れていません。

seed とは別に、行動・認知・学習傾向を決める数値パラメータ群 **Genome** を `genome.json` に持ちます。記憶や会話履歴は含まず、`kamimusuhi-genome` CLI で inspect / clone / mutate / diff できます。現状の接続は curiosity → 想起幅、reflection_depth → 内省頻度の 2 点です。詳細は [`docs/implementation/genome-v0.md`](./docs/implementation/genome-v0.md) を参照してください。

token が必要な endpoint では、runtime.json の `persona.provider.auth_env` に**環境変数名**を書きます（値は書きません）。Persona の外部送信にも `--privacy` が適用されます。locality 未指定の既存設定は `external` とみなし、`local-only` での暗黙の許可はしません。

```bash
# 上の demo で作った .local/demo を使用。ローカルで実際に管理する endpoint のみ宣言する。
cargo run -p kamimusuhi-runtime -- demo-continuity --dir .local/demo --phase resume \
  --id-seed 30 --persona openai-compatible \
  --persona-url http://127.0.0.1:11434/v1 --persona-model llama3.2 \
  --persona-locality local-host --privacy local-only
```

`--persona-locality` は `local-host` / `local-network` / `external` の **operator 宣言**であり、実測・attestation ではありません。永続設定は `persona.provider.locality`（`local_host` 等）です。Persona の URL を交換すると旧 endpoint の認証・private CA・locality は自動継承しません。必要な設定は新しい送信先に対して明示してください。

**検証範囲:** 自動テストは scripted HTTP/TLS endpoint と別プロセスでの境界検証です。実 LLM server に対する smoke test と能力・人格評価の実測は未記録です。transport のサイズ上限、対応範囲、DNS の制約は [監査結果](./docs/implementation/2026-09-10-spec-implementation-audit.md) を参照してください。

### 借りた認知資源を試す (Grok Bot 実験)

認知資源は別のマシンや別のサービスに置けます。置き換えても individual は移動しません。

```bash
# Tailscale 越しの llama.cpp (ctx 4096) を cognitive resource として
# 登録し、background turn で 1 回呼ぶ
./scripts/grokbot-resource-smoke.sh http://<TAILSCALE_IP>:8080/v1 qwen2.5-3b-instruct
```

借り先は Persona Core ではありません。private な経路で届くことと、その計算機を自分が
管理していることは別なので、locality は `external` のままです。詳細は
[`docs/experiments/grokbot-external-cognitive-resource.md`](./docs/experiments/grokbot-external-cognitive-resource.md) を参照してください。

テストと lint は次で回します。GitHub Actions も同じ script を実行します。

```bash
./scripts/ci-local.sh
```

## 現在の状態

**Alpha / v0.1 continuity slice 実装済み + 常設ノード構成（resident）が稼働中。**
現在の実装は二層です。`crates/` の個体 runtime が continuity・証拠・記憶を正本 SQLite で担保し、
その上で `kamimusuhi-resident`（バイナリ名 `kamimusuhi`）が tailnet 内の各マシンに常駐して
**OpenAI 互換の HTTP API**・個体対話・ノード間委譲・tool/MCP・承認フローを提供します。

- **常設構成**: `continuity` ノード（個体の正本・scheduler・K-CORE 監督）と `cognition` ノード
  （local LLM・GPU・Task Plane）を HTTP+bearer token で接続。LAN と tailnet の複数アドレスを
  `alt_urls` で自動切替し、外部サービス依存なしに tailnet で完結できます。
- **API**: `/v1/chat/completions`（privacy/cost guard 付き自動ルーティング）・
  `/v1/kamimusuhi/talk`（個体と話す）・`/v1/tasks` `/v1/agents` `/v1/commitments`
  `/v1/intercom` `/v1/tools` `/v1/library` `/task` ほか。詳細は
  [`deploy/resident/README.md`](./deploy/resident/README.md) と
  [`deepwiki/03-api-reference.md`](./deepwiki/03-api-reference.md)。
- **接続面**: `kamimusuhi chat`（CLI）、`kami`（TUI）、`kamimusuhi-desktop`（ネイティブ GUI /
  macOS アプリ）、Discord bot、[Slack bot（Socket Mode）](deploy/resident/slack.md)。
  どの面も同じ個体を使い、同じsubjectを設定すれば会話履歴も共有します。
- **姉妹個体**: `dialogue` を持つノード同士は別個体（intercom の envelope で会話。
  直接配送 + Cloudflare relay の任意 fallback）。
- **持続する目標**: Commitment Engine が checkpoint・再計画ラダー L0–L6・予算で
  再起動・失敗を跨いだ耐久目標を追跡します（`docs/implementation/commitment-engine.md`）。

**ドキュメント**: コードから逆引きした現状地図は [`deepwiki/`](./deepwiki/README.md)、
導入の最短ルートは [`deepwiki/02-quickstart.md`](./deepwiki/02-quickstart.md)
（tailnet 内の1台に resident を立てて API で使う手順）を参照してください。

上記 10 項目の continuity slice は Rust + SQLite で実装され、テストで検証されています。実装範囲は W0–W7:

- W0–W1: Cargo workspace、canonical continuity（single-writer、atomic activation、writer fencing、restart 復元、failpoint 検証）
- W2: canonical evidence と durable episodic/relationship memory、correction/supersession、domain separation
- W3: provenance を保つ Library、typed workspace、cognitive resource registry と deterministic fake
- W4: runtime `init` / `inspect` / `demo-continuity`、別プロセス restart、JSONL operational trace
- W5: 実 HTTP の OpenAI-compatible adapter、timeout/retry/error 分類、secret 非保存
- W6: 決定的な cognitive resource router（capability metadata / privacy 制約 / 理由付き決定）と、`rustls` による TLS
- W7: Persona Core 境界の強化。OpenAI-compatible backend、typed input envelope、外部 material と最終応答の分離。2026-09-10 に privacy / transport / attribution 境界を追加修正
- テキスト対話: APIの自由入力、相手ごとの原文履歴と再開、実測状態とMIO完了評価の入力、環境変数によるAPI認証。実APIの応答品質は接続先確定後に検証

未実装のもの（Persona Core の学習、K-Nerve、常時背景認知、sleep/dream、voice、multi-device embodiment、self domain の mutation、retention/deletion、K-Edge/K-Core など）は依然として設計段階です。詳細な達成範囲と既知の制約は [`docs/implementation/phase-1-implementation-result.md`](./docs/implementation/phase-1-implementation-result.md)（v0.1）と [`docs/implementation/phase-2-implementation-plan.md`](./docs/implementation/phase-2-implementation-plan.md)（W6）、[W7 実装結果](./docs/implementation/w7-persona-core-plan.md)、[2026-09-10 監査結果](./docs/implementation/2026-09-10-spec-implementation-audit.md) を参照してください。

最近の設計・調査は `docs/` に継続的に蓄積しています。外部研究の結果、かみむすび側の解釈、設計仮説、将来実験を混同しないことをルールにしています。

主要文書:

- [`docs/implementation/phase-1-implementation-result.md`](./docs/implementation/phase-1-implementation-result.md) — **v0.1 で何を証明し、何を実装していないか**（実測ベース）
- [`spec.md`](./spec.md) — **日本語の規範仕様**
- [`spec.en.md`](./spec.en.md) — English specification
- [`architecture.md`](./architecture.md) — 詳細アーキテクチャ（現状英語）
- [`docs/README.md`](./docs/README.md) — 知識ベース索引
- [`docs/research/landscape.md`](./docs/research/landscape.md) — 分野横断 Research Landscape
- [`docs/persona-core-training-taxonomy.md`](./docs/persona-core-training-taxonomy.md) — Persona Core の学習対象
- [`docs/persistent-agent-implementation-pitfalls.md`](./docs/persistent-agent-implementation-pitfalls.md) — 永続エージェントの実装失敗パターン
- [`docs/learned-discrete-reflex-layer.md`](./docs/learned-discrete-reflex-layer.md) — 学習可能な低遅延反射層
- [`docs/fly-brain-connectome-reference.md`](./docs/fly-brain-connectome-reference.md) — connectome / LIF 系からの K-Nerve 参照
- [`docs/sensory-nervous-system.md`](./docs/sensory-nervous-system.md) — 人工感覚神経系
- [`docs/speech-and-vocal-expression.md`](./docs/speech-and-vocal-expression.md) — 音声・発話運動系
- [`docs/native-runtime-stratification.md`](./docs/native-runtime-stratification.md) — native / Python 実装層分離
- [`docs/self-infrastructure-agency.md`](./docs/self-infrastructure-agency.md) — computational embodiment / 自己インフラ認識

## License

MIT. [`LICENSE`](./LICENSE) を参照してください。

## コード自己改善とWeb操作

主推論自身による[直接ツール実行・委譲失敗からの継続](docs/primary-agent.md)に対応します。

resident のツールとして、[コード修正・テスト・評価・適用](docs/code-self-improvement.md)、
[curl形式のHTTP通信](docs/curl-tool.md)、[Agora登録・投稿・返信](docs/agora.md)、
[体内のheadlessブラウザ](docs/internal-browser.md)、
[AgentHub Cloud Boardの一覧・検索・詳細参照](docs/agenthub.md)、
[登録repoのGit操作](docs/git-tool.md)、[登録サービスの状態確認・再起動](docs/service-control.md)を利用できます。
有効化するノードと個体の設定例は各手順を参照してください。
