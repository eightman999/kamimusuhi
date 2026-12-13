# 澪 for Android

Android 8.0 以降で常設の澪と話せる Kotlin / Jetpack Compose クライアント。端末にモデルや個体のデータベースは置きません。アバターはビルド時に [Web 版の素材](../deploy/resident/dashboard/assets/) から取り込みます。

## 接続する

1. 「サーバーURL」に、普段使っている [resident](../deploy/resident/README.md) の HTTPS オリジンを入力します。パス、クエリ、ユーザー情報、リダイレクトを使う構成には対応していません。
2. 信頼する接続先であることを確かめて、端末上で接続トークンと会話 ID を入力します。Web 版で使っている `subject` と一致させると同じ履歴が開きます。初期値は `local-user` です。先頭を英数字にして英数字と `- _ .` を64文字以内で使えます。横断閲覧用の `all` と `*` は使用できません。
3. 「接続して始める」で会話履歴を取得できたら接続情報を保存します。端末の「接続を解除」でトークン、下書き、通知の設定を消去できます。サーバー上の会話は残ります。

接続情報、入力中の下書き、送信結果の未確認メッセージを Android Keystore の鍵で暗号化します。アクセストークンを APK や Gradle 設定に含める必要はありません。デバッグ版は端末内の試験用に `http://127.0.0.1` だけ平文も許可します。実データには HTTPS を使ってください。

## 日常の使い方

- **今日**ではサーバー全体の承認待ち、作業の質問、完了報告、記事を確認できます。承認は操作名と引数を確認し「承認して実行」を押したときに実行されます。サーバーの運用者用です。会話 ID はアクセス権の境界にはなりません。
- **会話**では選んだ会話の直近60件を取得します。テキストを共有すると確認画面が開き、追加した内容を編集して送れます。送信結果が分からない場合は自動で再送しません。履歴を更新して届いていれば「確認済み」、届いていなければ「下書きへ」を選びます。
- **応答の内訳**は[判断、生成、評価のモデルと所要時間](../docs/implementation/resident-generation-quality.md)を表示します。生成元が一意に分かる場合だけ返信にモデル名を添えます。旧版サーバーや古い履歴では省略されます。
- **音声入力**は端末の音声認識アプリを開き、結果を下書きに追加します。オフラインを優先するよう依頼しますが、認識アプリが外部処理する場合があります。返信のスピーカーで端末の日本語オフライン音声による読み上げと停止を切り替えます。
- **記憶**は出来事と関係性の記憶を各24件まで取得します。根拠の件数と記録時刻があれば表示します。「訂正を相談」は会話の下書きを作ります。保存済みの記録を直接書き換えません。
- **通知**は初期状態でオフです。オンにすると、最初の取得結果を基準に、承認、質問、完了、未読記事の新着を WorkManager が約30分ごとに確認します。OS の省電力設定や通信状況で遅れる場合があります。本文は通知せず、タップすると「今日」が開きます。ホームウィジェットからは「今日」「入力」「音声」を開けます。

## ビルドと検証

JDK 17 と Android SDK 36 を使います。リポジトリの `android` で実行してください。

```sh
./gradlew --console=plain :app:testDebugUnitTest :app:lint :app:lintRelease :app:assembleDebug :app:assembleDebugAndroidTest
```

デバッグ APK は `app/build/outputs/apk/debug/app-debug.apk` です。テスト APK は新規のデバッグ環境用です。検証専用エミュレータを選んでから実行します。接続情報や下書きがある場合、テストはその環境を変更せず該当項目をスキップします。

```sh
adb -s "$ANDROID_SERIAL" install -r app/build/outputs/apk/debug/app-debug.apk
adb -s "$ANDROID_SERIAL" install -r app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
adb -s "$ANDROID_SERIAL" shell am instrument -w -r com.furinlab.eightman.mio.debug.test/androidx.test.runner.AndroidJUnitRunner
```

出力の各テスト名について、終了時に `INSTRUMENTATION_STATUS_CODE: 0` が記録されていることを確認します。前提条件でスキップしたときは負のコードが出るため、末尾の件数だけでは区別できません。

## 常設環境に触れずに試す

[モデル切り替えの検証手順](../docs/implementation/resident-generation-quality.md)でデバッグ用の resident と runtime をビルドし、リポジトリ直下で次を実行します。

```sh
python3 scripts/smoke-resident-quality.py --serve --port 18430
```

別の端末で検証専用エミュレータに限ってポートを転送します。サーバーは一時的な個体と模擬モデルを使います。

```sh
adb -s "$ANDROID_SERIAL" reverse tcp:18430 tcp:18430
```

デバッグ版の接続先を `http://127.0.0.1:18430` にします。この試験用サーバーはループバック専用で認証がないため、トークン欄には任意のダミー文字列を入れます。テスト終了時にアプリで接続を解除し、`adb -s "$ANDROID_SERIAL" reverse --remove tcp:18430` を実行して、サーバーを Ctrl+C で終了します。
