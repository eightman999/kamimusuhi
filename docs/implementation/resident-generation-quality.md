# 会話の評価結果を次のモデル選択に使う

澪の対話で、回答を作ったモデルが何回採用され、何回修正や却下を受けたかを既存の評価から集計する。評価のためだけの追加推論は発生しない。

## 観測できること

- `POST /v1/kamimusuhi/talk` と `POST /v1/kamimusuhi/history` の `routes` は、その resident を通った呼び出しの完了順。各要素に `stage`（`decision`、`generation`、`evaluation`、`unknown`）、`tier`、`model`、`lane`、`ok`、`latency_ms`、`selected`、`selection_reason`、既知のトークン数と費用が入る。並列実行があり、所要時間の合計とターン全体の経過時間は異なる。
- 従来の `route` と `tier` は採用された回答の生成元を示す。照合できなければ null。旧ホストの単一呼び出しは互換のため `stage: unknown` のまま表示する。旧履歴には `routes` がない場合もある。
- `quality_bps` は呼び出しごとの評価で、採用が 10000、修正要求・却下が 0、未評価が null。`quality_recorded` はその評価が実際に次のルーティングに使う標本へ入ったかを示す。応答生成に成功しただけでは加点しない。
- `GET /status` の `routing.completions.<tier>.generation_quality.<lane>` は有効な評価がある用途だけを返す。`quality_samples` は集計上の評価数、`quality_bps` は平均採用率のベーシスポイント。モデルによる根拠・帰属・タスク適合性を含む応答審査の結果であり、正答率や人格の一貫性を独立に検証した値ではない。

## どの候補に評価をつけるか

1. 対話ホストが担当するターン ID を provider worker 起動時にも渡す。worker は平文 HTTP の loopback 宛てにだけターンと処理段階を付ける。生成には入力 evidence ID、言語プロバイダ ID、試行番号から求めた照合キーを使う。外部モデルのプロンプトにこれらのヘッダーを転送しない。
2. resident は明示的なターン ID が一致した直結の呼び出しを記録する。推測したターン、リバースプロキシ経由、旧 worker の情報は品質判定に使わない。並列候補や修正前後の候補が同じ文章を返しても、別の試行として扱う。
3. runtime が現在の候補・証拠に対して検証した評価と、resident が実際に受け取った生成内容のダイジェストと照合キーが一意に一致した場合に限る。ツール呼び出し途中の出力、本文が後処理で変わったケース、応答審査のないローカル規則やフォールバック、曖昧な重複は欠測。上限の64呼び出しを超えたターンは `routes_truncated: true` とし、全評価を欠測とする。照合用キーと候補のダイジェストは表示用の経路履歴へ書き込まない。
4. 自動選択されたチャット用途で、当該 tier の設定モデルまたは申告済み別名に一致する結果だけを集計する。強制したモデルの評価、判断・審査の成功、無関係なタスクの成績は含めない。
5. 既存の修正回数と候補選択を維持する。最終却下はホストが明示的に報告し、resident は失敗（HTTP 502、`gate_refused`）として記録する。回答本文の配信や EOF とみなした別ホストでの再試行は行わない。

## モデル選択

- 既存の privacy、identity、モデルの互換性、健全性、費用制限と容量制限を適用する。明示指定は変更しない。判断、応答審査、ツール審査には生成用評価を流用しない。
- 用途別の設定優先度、課金区分の優先順位、空き枠の有無が同じ候補でのみ生成評価を比べる。評価が4件以上のとき、未採用率を10パーセントポイント単位で切り捨てた値の小さい順に並べ、同じなら従来の待ち時間、残量等の順を使う。未計測・少数標本には不利な補正をかけず、試行機会を残す。評価によって先頭が変わった時は `selection_reason: generation_quality` になる。
- 評価はプロセス内で tier × 用途ごとに保持し、64評価に達したら次の記録時に件数と合計を半減する。通信成否の集計とは独立。1時間新しい評価がない場合は古い成績による固定化を防ぐため無評価に戻す。resident 再起動でもリセットする。
- ルーティングの変更は identity declaration のレビュー対象。既存の個体について暗黙の承認や本番設定の書き換えはしない。

## ローカル検証

リポジトリ直下で実行する。

```sh
cargo build --locked -p kamimusuhi-runtime --bin kamimusuhi-runtime -p kamimusuhi-resident --bin kamimusuhi
cargo test --locked -p kamimusuhi-resident --lib turn_routes::
cargo test --locked -p kamimusuhi-runtime --lib route_gate::tests
python3 scripts/smoke-resident-quality.py
```

スモークテストは一時ディレクトリで専用の個体を作り、そこだけでテスト用の宣言を受理する。実際の resident、対話ホスト、worker と loopback 上の模擬プロバイダを使い、修正、採用、経路の変更、履歴、最終却下を検査する。両候補の審査を HTTP 503 で停止させたケースでは、ローカル規則で配信できても評価を欠測のままに保つことを確認する。実サービスの品質改善や本番速度は別途測定する。

クライアントの手動試験には `python3 scripts/smoke-resident-quality.py --serve --port 18430` を使える。このモードでは自動試験を行わず、Ctrl+C で停止するまで loopback で通常の模擬応答を返す。実データや本物のトークンは使用しない。
