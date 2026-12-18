# 澪 3D の素材と利用コード

澪の既存のデザインをもとに、頭部・肩・手の形状、表情、髪、衣装、装飾、リグを本プロジェクト用に構成しました。以下のライセンス表記はそれぞれの素材・コードに対応します。澪のキャラクター全体を MIT で再配布するという表明は含みません。

## 素材

「澪」と編集用データは提供された 3D モデル（SHA-256 119ed7bee3a878a233d4a510504abda241fe812b66811804fae0d90544326ca1）を基にしています。原型のパーツ分割、接合箇所の修復、手指の再造形、表情、配色、リグ、モーションはローカルで制作しました。素材そのものの再配布権は付与しません。外部サービスへの再送信は行っていません。

ビューアで選べる従来の3衣装では、澪専用の断面曲線から生成した頭部と次の CC0 素材を使います。

[Blender Studio, Human Base Meshes](https://www.blender.org/download/demo-files/) v1.4.1 より、肩から上腕、手の一部を取り出し、変形・再分割・彩色・ウェイト設定を行いました。[CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) で公開された [元ファイル](https://download.blender.org/demo/asset-bundles/human-base-meshes/human-base-meshes-bundle-v1.4.1.zip) です。

## Humanoit

[ソース](https://github.com/azakhary/humanoit/tree/577032eaa47d7a0e7d3e17f314a07f1b88553ba8) と [コンポーネント別の利用条件](https://github.com/azakhary/humanoit/blob/577032eaa47d7a0e7d3e17f314a07f1b88553ba8/LICENSES.md) を参照してください。虹彩、視線、待機動作、UHV1 のサンプリングを利用しています。従来の衣装では髪のガイド、布の曲げも利用します。検証時にモーションリーダーも使用します。外部の人物データ、サンプルキャラクター、顔マップ、音声推論モデルや Companion は同梱していません。

MIT License

Copyright (c) 2026 Avetis Zakharyan and Humanoit contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Three.js 0.181.2

[Three.js](https://github.com/mrdoob/three.js/tree/r181) を描画と glTF 入出力に使っています。

The MIT License

Copyright © 2010-2025 three.js authors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
