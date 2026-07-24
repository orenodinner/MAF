# MAF v0.1 Comic Reading Route Profile 仕様書

この文書は、`A:\comic_readingNum` が事前推論した漫画ページの閲覧経路を、既存の MAF v0.1 Resized Page Mode に格納するための拡張仕様である。

- 文書バージョン: 1.0
- 基礎形式: MAF v0.1 Resized Page Mode
- 拡張プロファイル名: `comic_reading_route`
- 拡張プロファイルバージョン: `1.0`
- 想定クライアント: Swift 6 / SwiftUI + UIKit
- 基準端末画面: 390 x 844 logical points
- 推論元: `A:\comic_readingNum`

本仕様は MAF の固定ヘッダー、Primary Index、画像チャンク、Backup Index の配置を変更しない。経路データは非圧縮 Index JSON 内へ追加する。既存ビューアは未知のフィールドを無視して従来どおりページ画像を表示できる。

## 1. 目的

PC で漫画ページを事前解析し、ページ画像と次の情報を1個の `.maf` ファイルへ格納する。

- 安全なガイド表示可否
- コマの閲覧順
- 各閲覧ステップの中心位置
- 文字を読める表示倍率
- 縦長・横長コマ内の移動区間
- 台詞を見切れさせないための注意領域
- 推論品質とフォールバック理由

iPhone は重い機械学習を実行せず、MAF の Index と必要な画像チャンクだけを読み、オフラインでガイド閲覧できる。

閲覧順は `comic_readingNum` のアノテーション由来の順序を正とする。吹き出しや台詞領域は順序を変更せず、閲覧中心を必要最小限補正するためだけに使う。

## 2. 適合性と後方互換性

### 2.1 物理形式

適合ファイルは `MAF_FORMAT_SPEC.md` の MAF v0.1 Resized Page Mode に従う。

```text
Fixed Header 4096 bytes
Primary Index JSON
Page image chunks
Backup Index JSON
```

次の既存値は変更しない。

| 項目 | 値 |
|---|---|
| Magic | `MAF0.1\n\0` |
| Header `version` | `0.1` |
| Index `version` | `0.1` |
| Index `mode` | `resized_page` |
| Index `tiling` | `false` |

### 2.2 Reader の互換性

- 従来 Reader は `extensions`、`reading_route`、`guide` を無視して画像だけを表示してよい。
- 本プロファイル対応 Reader は、トップレベルの拡張宣言とページごとの `guide` を検証してからガイド表示する。
- 未知の任意フィールドは無視する。
- 未対応の `comic_reading_route` major version はガイドだけを無効化し、ページ全体表示を継続する。
- ガイド不正を MAF 全体の画像閲覧失敗にしてはならない。

## 3. 格納方式

経路データは Index JSON に直接格納する。v1 では経路用の独立バイナリチャンクを追加しない。

理由:

- iPhone は起動時に Index を取得するため、追加 I/O なしで経路を参照できる。
- 1ページ数ステップ程度の JSON は画像本体に比べて小さい。
- Primary Index と Backup Index が同じ経路データを保持する。
- 既存の画像チャンク配置と Reader 実装を維持できる。

`mafpack` の現行実装上、Index JSON は 64 MiB 以下でなければならない。詳細ポリゴンによって上限を超える場合、ポリゴンを簡略化するか任意フィールドを省略する。画像、OCR本文、モデル重みを Index 内へ Base64 格納してはならない。

## 4. Top-Level Index 拡張

既存 Index に `extensions` と `reading_route` を追加する。

```json
{
  "format": "MAF",
  "version": "0.1",
  "mode": "resized_page",
  "tiling": false,
  "created_by": "mafpack-rs",
  "metadata": {
    "title": "Sample Book",
    "language": "ja",
    "reading_direction": "rtl"
  },
  "extensions": {
    "comic_reading_route": "1.0"
  },
  "reading_route": {
    "schema_version": "1.0",
    "generator": {
      "name": "comic-reading-engine",
      "version": "2026.07.19"
    },
    "coordinate_system": "normalized_top_left",
    "bbox_format": "xyxy",
    "reference_viewport_points": [390, 844],
    "default_zoom_multiplier": 3.2,
    "reading_direction": "rtl",
    "created_at": "2026-07-19T12:00:00+09:00"
  },
  "page_count": 180,
  "pages": []
}
```

### 4.1 `extensions`

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `comic_reading_route` | string | yes | 本プロファイルのバージョン。v1 は `1.0` |

### 4.2 `reading_route`

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `schema_version` | string | yes | 経路データスキーマ。`1.0` |
| `generator` | object | yes | 推論エンジン名とバージョン |
| `coordinate_system` | string | yes | `normalized_top_left` 固定 |
| `bbox_format` | string | yes | `xyxy` 固定 |
| `reference_viewport_points` | `[number, number]` | yes | 経路生成時の logical points。既定 `[390, 844]` |
| `default_zoom_multiplier` | number | yes | ページ幅フィット倍率に対する読書倍率。既定 `3.2` |
| `reading_direction` | string | yes | `rtl`、`ltr`、`vertical` |
| `created_at` | string | yes | ISO 8601 |
| `model_versions` | object | no | panel、order、speech 等のモデル識別子 |

`reading_route.reading_direction` は経路生成条件、`metadata.reading_direction` は書籍のページ送り方向を表す。通常は一致させる。

## 5. 座標規約

### 5.1 正規化座標

経路の正準座標は、EXIF orientation 適用後の推論対象画像に対する正規化座標である。

- 原点: 左上
- X 軸: 右方向が正
- Y 軸: 下方向が正
- 値域: `0.0` 以上 `1.0` 以下
- bbox: `[x1, y1, x2, y2]`
- `x2`, `y2`: 右端・下端

正規化により、MAF 作成時にページ画像を縮小しても同じ位置を指せる。

```text
xNorm = sourceX / inferenceImageWidth
yNorm = sourceY / inferenceImageHeight

encodedX = xNorm * page.image.width
encodedY = yNorm * page.image.height
```

### 5.2 精度

- 正規化座標は JSON number で保存する。
- Writer は小数点以下6桁以上を推奨する。
- Reader は端部誤差を吸収するため、検証後に `0.0...1.0` へ微小クランプしてよい。
- `NaN`、`Infinity`、負値、1.0を明確に超える値は禁止する。

### 5.3 推論元寸法

各ページの `guide.coordinate_source` は、正規化に使用した画像寸法を記録する。これは監査と変換検証用であり、Reader の表示計算は正規化座標と `page.image.width/height` を使用する。

## 6. Page Entry 拡張

既存の各 `pages[]` 要素に、画像整合性情報と `guide` を追加する。

```json
{
  "id": "p0001",
  "index": 0,
  "label": "1",
  "type": "page",
  "source_name": "001.jpg",
  "source": {
    "width": 1221,
    "height": 1920,
    "format": "jpg"
  },
  "resize": {
    "applied": true,
    "output_width": 916,
    "output_height": 1440
  },
  "image": {
    "codec": "avif",
    "offset": 221196,
    "size": 218980,
    "width": 916,
    "height": 1440,
    "quality": 38,
    "sha256": "64 lowercase hexadecimal characters"
  },
  "guide": {}
}
```

`image.sha256` は画像チャンクそのものの byte sequence に対する SHA-256 とする。本プロファイルでは必須であり、Index のオフセット確定後に変化しない。

`source.sha256` はアーカイブ内または入力フォルダ内の原画像ファイル byte sequence に対する SHA-256 とし、本プロファイルでは必須とする。これは推論結果と MAF ページの対応付けに使う。`source.sha256` と `image.sha256` は、無変換で同一 bytes を格納した場合を除き一致しない。

## 7. Page Guide

### 7.1 Schema

```json
{
  "schema_version": "1.0",
  "mode": "guided",
  "reason": "regular_panel_layout",
  "coordinate_source": {
    "width": 1221,
    "height": 1920,
    "orientation_applied": true
  },
  "bound_image_sha256": "same value as page.image.sha256",
  "quality": {
    "panel_count": 6,
    "panel_confidence": 0.94,
    "order_confidence": 0.96,
    "requires_review": false,
    "warnings": []
  },
  "steps": []
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `schema_version` | string | yes | `1.0` |
| `mode` | string | yes | `guided`、`page`、`manual` |
| `reason` | string | yes | ガイド採用理由またはフォールバック理由 |
| `coordinate_source` | object | yes | 正規化に用いた画像寸法と向き補正状態 |
| `bound_image_sha256` | string | yes | 対象 `image` チャンクとの結合 |
| `quality` | object | yes | ページ単位の品質情報 |
| `steps` | array | yes | 閲覧ステップ。配列順が正準再生順 |

`quality.panel_count` はステップ数ではなく、分割前の採用コマ数を表す。同一 `unit_id` の複数 segment は1コマとして数える。

### 7.2 `mode`

| mode | Reader 動作 |
|---|---|
| `guided` | `steps` の配列順に拡大・移動する |
| `page` | ページ全体を表示する。`steps` は空配列とする |
| `manual` | ガイドを使わず通常ビューアとして表示する。`steps` は空配列とする |

`guided` では `steps` が1件以上必要である。Reader は `panel_order` で並べ替えず、常に `steps` の格納順を使用する。`panel_order` は検証と表示用である。

### 7.3 フォールバック理由

- `fewer_than_two_reliable_panels`
- `page_art_or_onepage_art`
- `low_confidence_panel`
- `overlapping_panel_candidates`
- `too_many_detected_panels`
- `inference_failed`
- `unsupported_image`
- `user_disabled_guided_mode`
- `missing_route_data`

## 8. Guide Step

```json
{
  "step_id": "p0001_s001",
  "unit_id": "p0000_u001",
  "panel_order": 1,
  "segment_index": 1,
  "segment_count": 1,
  "unit_type": "panel",
  "source_bbox_norm": [0.359541, 0.100521, 0.927928, 0.366667],
  "source_polygon_norm": [
    [0.359541, 0.100521],
    [0.927928, 0.100521],
    [0.927928, 0.366667],
    [0.359541, 0.366667]
  ],
  "center_norm": [0.643735, 0.233594],
  "zoom_multiplier": 3.2,
  "attention_boxes_norm": [
    [0.737101, 0.109375, 0.909091, 0.223958]
  ],
  "confidence": 0.94,
  "reason": "base_reading_zoom",
  "transition": {
    "duration_ms": 280,
    "curve": "ease_in_out"
  }
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `step_id` | string | yes | ページ内で一意なステップID |
| `unit_id` | string | yes | `comic_readingNum` の reading unit ID |
| `panel_order` | integer | yes | 1始まりのコマ順。同一コマ分割時は重複可 |
| `segment_index` | integer | yes | 同一コマ内の1始まり区間番号 |
| `segment_count` | integer | yes | 同一コマの総区間数 |
| `unit_type` | string | yes | `panel`、`frame_and_art` 等の推論単位種別 |
| `source_bbox_norm` | number[4] | yes | 対象コマまたはreading unitの正規化bbox |
| `source_polygon_norm` | number[][2] | no | コマ形状。表示・診断用 |
| `center_norm` | number[2] | yes | iPhone画面中央に置く点 |
| `zoom_multiplier` | number | yes | ページ幅フィット倍率に対する倍率 |
| `attention_boxes_norm` | number[][4] | no | 台詞等を残すための制約領域 |
| `confidence` | number | yes | `0.0...1.0` |
| `reason` | string | yes | 中心・分割の生成理由 |
| `transition` | object | no | 推奨アニメーション |

### 8.1 順序と分割

- 最初の要素はアノテーション由来の最初のコマである。
- 通常コマは `segment_index = 1`、`segment_count = 1` とする。
- 表示領域の2倍を超える大コマだけ複数ステップへ分割する。
- 縦長コマは上から下へ格納する。
- 横長コマは日本漫画の既定で右から左へ格納する。
- 分割された同一コマでは `unit_id` と `panel_order` を共有する。

### 8.2 閲覧中心

- `center_norm` はコマ中心または `route_point` を基準にする。
- 吹き出しの平均位置を中心にしてはならない。
- `attention_boxes_norm` が表示外になる場合だけ最短距離で補正する。
- 注意領域はステップ順を変更してはならない。

### 8.3 倍率

`zoom_multiplier` は、ページ画像を画面幅へフィットさせた倍率に対する比率である。

```text
fitWidthZoom = viewportWidthPoints / encodedImageWidthPixels
targetZoomScale = fitWidthZoom * step.zoom_multiplier
```

`comic_readingNum` の現行 `ViewportStep.zoom` から変換する場合:

```text
zoom_multiplier = ViewportStep.zoom / (referenceViewportWidth / inferenceImageWidth)
```

既定値は `3.2`。Reader は Retina の物理解像度ではなく safe area 内の logical points を使う。

## 9. `comic_readingNum` からの変換規則

`PageReadingRoute` と `ViewportStep` は次のように変換する。

| `comic_readingNum` | MAF route profile |
|---|---|
| `PageReadingRoute.mode` | `page.guide.mode` |
| `PageReadingRoute.reason` | `page.guide.reason` |
| `PageReadingRoute.steps[]` の配列順 | `page.guide.steps[]` の配列順 |
| `ViewportStep.unit_id` | `unit_id` |
| `ViewportStep.order` | `panel_order` |
| `ViewportStep.unit_type` | `unit_type` |
| `ViewportStep.center` | 寸法で除算して `center_norm` |
| `ViewportStep.source_bbox` | 寸法で除算して `source_bbox_norm` |
| `ViewportStep.zoom` | 画面幅フィット倍率で除算して `zoom_multiplier` |
| `ViewportStep.reason` | `reason` |
| `ViewportStep.confidence` | `confidence` |
| `ViewportStep.segment_index` | `segment_index` |
| `ViewportStep.segment_count` | `segment_count` |
| reading unit `frame_polygon` | 正規化して `source_polygon_norm` |
| reading unit `attention_boxes` | 正規化して `attention_boxes_norm` |

`ViewportStep.viewport_bbox` と `viewport_center` は基準端末に依存する派生値なので、正準データとして保存しない。必要なら診断用任意フィールド `reference_viewport_bbox_norm` として保存してよい。iPhone は実画面サイズから再計算する。

MAF の `pages[]` と推論ページは、次の優先順で対応付ける。

1. 原画像 SHA-256
2. 正規化済み `source_name`
3. `page_index`

曖昧な対応付けを黙って採用してはならない。対応不能ページは `mode = page`、`reason = missing_route_data` とする。

## 10. 完全な Page Entry 例

```json
{
  "id": "p0001",
  "index": 0,
  "label": "1",
  "type": "page",
  "source_name": "001.jpg",
  "source": {
    "width": 1221,
    "height": 1920,
    "format": "jpg",
    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  },
  "resize": {
    "applied": true,
    "policy": "fit_max",
    "output_width": 916,
    "output_height": 1440
  },
  "image": {
    "codec": "avif",
    "offset": 250000,
    "size": 218980,
    "width": 916,
    "height": 1440,
    "quality": 38,
    "bit_depth": 8,
    "chroma": "yuv420",
    "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
  },
  "guide": {
    "schema_version": "1.0",
    "mode": "guided",
    "reason": "regular_panel_layout",
    "coordinate_source": {
      "width": 1221,
      "height": 1920,
      "orientation_applied": true
    },
    "bound_image_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "quality": {
      "panel_count": 1,
      "panel_confidence": 0.94,
      "order_confidence": 0.96,
      "requires_review": false,
      "warnings": []
    },
    "steps": [
      {
        "step_id": "p0001_s001",
        "unit_id": "p0000_u001",
        "panel_order": 1,
        "segment_index": 1,
        "segment_count": 1,
        "unit_type": "panel",
        "source_bbox_norm": [0.359541, 0.100521, 0.927928, 0.366667],
        "center_norm": [0.643735, 0.233594],
        "zoom_multiplier": 3.2,
        "attention_boxes_norm": [],
        "confidence": 0.94,
        "reason": "base_reading_zoom",
        "transition": {
          "duration_ms": 280,
          "curve": "ease_in_out"
        }
      }
    ]
  }
}
```

## 11. iPhone Reader アルゴリズム

1. MAF Header と Primary Index を検証する。
2. `extensions.comic_reading_route` の major version を確認する。
3. 対象ページの画像チャンク範囲を検証し、SHA-256 を確認する。
4. `guide.bound_image_sha256 == image.sha256` を確認する。
5. `guide.mode` が `guided` でなければページ全体を表示する。
6. `steps` を格納順に検証する。
7. 実画面の safe area 内サイズから `fitWidthZoom` を計算する。
8. `center_norm` を encoded image pixels へ復元する。
9. `targetZoomScale` と、中心点が画面中央になる `contentOffset` を計算する。
10. 画像端ではガイド用余白を使い、中心点を不自然に下や横へずらさない。

Swift 相当の計算:

```swift
let sourceX = step.centerNorm[0] * imagePixelWidth
let sourceY = step.centerNorm[1] * imagePixelHeight
let fitWidthZoom = viewportWidthPoints / imagePixelWidth
let targetZoomScale = fitWidthZoom * step.zoomMultiplier
```

`UIScrollView` の contentOffset を画像範囲へ単純クランプすると、上端のコマ中心が画面中央からずれる。Reader は上下左右に画面半分相当のガイド用余白を設けるか、パディングしたコンテナ座標で中心を維持する。

## 12. Reader の安全なフォールバック

次の場合はガイドだけを無効化し、ページ全体表示へ切り替える。

- 拡張プロファイルまたは schema version が未対応
- `guide` がない
- `mode != guided`
- `bound_image_sha256` が不一致
- `steps` が空
- `center_norm` または bbox が範囲外
- `panel_order`、`segment_index`、`segment_count` の整合性がない
- `zoom_multiplier` が Reader の安全範囲外
- `confidence` がアプリ設定値未満
- JSON number が有限値でない

フォールバック後もページ送り、ピンチズーム、パンを利用できなければならない。

## 13. Writer 検証

### 13.1 構造検証

- MAF v0.1 の Header と Index 範囲が正しい。
- Primary Index と Backup Index が byte-equal である。
- `page_count == pages.length` である。
- 全画像チャンクの `offset + size` がファイル内にある。
- Index JSON が 64 MiB 以下である。

### 13.2 経路検証

- 全ページに `guide` がある。経路不明ページも `mode = page` として記録する。
- `guided` ページは1ステップ以上、`page` と `manual` は0ステップである。
- `step_id` はページ内で一意である。
- `center_norm`、bbox、polygon、attention box は `0.0...1.0` 内にある。
- bbox は `x1 < x2` かつ `y1 < y2` である。
- `segment_index` は `1...segment_count` 内にある。
- 同一 `unit_id` の segment は欠番なく配列内で連続する。
- `zoom_multiplier > 0` かつ有限値である。
- confidence は `0.0...1.0` 内にある。
- `image.sha256` は実チャンクと一致する。
- `source.sha256` は入力した原画像 bytes と一致する。
- `guide.bound_image_sha256 == image.sha256` である。

### 13.3 回帰検証

- `2f008f255b98eadeea5d.jpg` は右上の第1コマを基準とし、吹き出しを開始基準にしない。
- 縦長コマは上から下へ分割される。
- 横長コマは右から左へ分割される。
- ぶち抜きや低信頼ページは `page` へフォールバックする。
- 単一コマは `page` または1個のガイドステップになる。
- MAF 画像が縮小されても、正規化中心の復元位置が推論元に対して1 encoded pixel以内で一致する。

## 14. ユーザー修正と再推論

配布済み MAF は不変ファイルとして扱う。ユーザーの中心・順序修正、最終閲覧位置、ガイド無効化設定はアプリ側データベースへ次のキーで保存する。

```text
(MAF file identity, page.id, page.image.sha256, route schema major version)
```

再推論結果を MAF へ反映する場合は、Index サイズと画像オフセットが変わり得るため、Primary Index だけを上書きせず MAF 全体を一時ファイルへ再構築し、検証成功後に置換する。

## 15. セキュリティとプライバシー

- MAF を信頼できない入力として扱い、全 offset、size、加算オーバーフローを検証する。
- Index サイズ、ページ数、ステップ数、polygon 点数にアプリ上限を設ける。
- `source` と `source_name` をファイルパスとして解決しない。
- 画像デコードはメインスレッド外で行う。
- v1 は漫画画像から認識した台詞本文を保存しない。
- ログへ画像、OCR本文、認証情報を出力しない。
- モデル内部特徴量や候補アクションの学習データは本プロファイルへ含めない。

## 16. 受入条件

- 既存 MAF v0.1 Reader でページ画像を読める。
- 対応 Reader でネットワークなしに Index と画像チャンクだけからガイド閲覧できる。
- MAF への縮小格納後もコマ中心と順序が維持される。
- 第1コマから順に文字を読める倍率で移動できる。
- ページ端でも閲覧中心が不自然にずれない。
- 任意の時点でページ全体表示へ戻れる。
- 推論失敗またはガイド不正ページでも読書を継続できる。
- Primary/Backup Index、画像 SHA-256、経路 schema の自動検証ができる。

## 17. 実装順

1. `comic_readingNum` の `PageReadingRoute` を本プロファイルへ変換する exporter を作る。
2. route profile の JSON Schema と fixture を追加する。
3. `mafpack` に route JSON の読込、ページ対応付け、正規化、Index 埋込を追加する。
4. `mafpack inspect --json` と validator に guide 検査を追加する。
5. 既存171ページと回帰対象ページで変換・検証する。
6. iPhone Reader に Index decode、ガイド移動、手動復帰、フォールバックを実装する。

## 18. `mafpack` 実装

`mafpack`では次のCLIで本プロファイルを生成する。

```powershell
.\target\release\mafpack.exe pack .\book.zip .\book.maf `
  --infer-reading-route `
  --comic-reading-root A:\comic_readingNum `
  --python python
```

GUIでは`漫画ページ経路を推論してMAFへ格納する`を有効にする。推論を有効にしない従来変換では、経路拡張とSHA-256フィールドを追加せず、従来のMAF v0.1出力を維持する。

生成時の台詞検出はProduction v1の正式設定である`auto`を既定で使用する。CLIでは`--reading-route-speech auto`、GUIでは`Production v1（auto）`と表示する。`heuristic`と`none`は検証用の非Production設定であり、格納する本プロファイルのschemaには影響しない。

## Production v2 グリッド経路拡張

`reading_route.profile = "grid_route_production_v2"`の場合、コマ単位の全候補を移動する代わりに、3列×可変行の表示グリッド中心を`guide.steps`へ格納する。`guide.grid`は`[rows, columns]`、各stepの`unit_type`は`viewport_grid`、`center_norm`は画面中心、`source_bbox_norm`は対応グリッドセルを表す。全体表示判定ページは`guide.mode = "page"`かつstepsを空にする。

使用モデルは`reading_route.model_versions`へ`full_page_binary_v2`、`row34_boundary_heatmap_v3`、`row34_safe_recovery_v4`、`grid_route_ranker_schema_1.6`として記録する。既存MAFへの追加では画像チャンクを再圧縮せず、IndexとBackup Indexおよびguideだけを再構築する。

各ページの`guide.horizontal_sweep`には、スマートフォンの縦幅に合わせた横往復表示用として
`horizontal_sweep_production_panel_fusion_v2`の推論結果を格納する。`round_trips`は0〜3、
通常ページの`pass_count`は`2 * round_trips + 2`、開始点は`top_right`、終了点は
`bottom_left`とする。`single_image = true`の場合は移動しないため`round_trips = 0`、
`pass_count = 1`とし、通常の0往復（2パス）と区別する。従来の`guide.steps`は互換表示用に
維持し、対応ビューアは`guide.horizontal_sweep`を優先してよい。

向き補正が不要なJPEG/PNG/WebPは推論用PNGへ再エンコードせず、経路生成に不要な検出JSON・マスク出力を省略する。コマ候補はProduction v1のMask2FormerとYOLOから生成し、`candidate_action_integrated_v1`でKEEP / REMOVE / RECOVERを決定し、`reading_order_integrated_v1`で順序を決定する。同じページデータ、モデル、推論実装、台詞検出モード、GPUバッチに対する経路bundleは`comic_readingNum/.cache/maf_reading_routes`から再利用できる。キャッシュを利用した場合も、ページ数、ページ名、guide構造を検証してからIndexへ格納する。

`auto`台詞検出では、同じNDLOCRモデル・CPU設定・信頼度閾値を維持したまま未処理ページを1回のプロセスで事前処理し、従来と同じ画像SHA-256単位の結果キャッシュへ保存してよい。
