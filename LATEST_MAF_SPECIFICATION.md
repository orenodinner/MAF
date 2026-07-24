# MAF v0.1 最新統合仕様書

- 文書バージョン: 2.0
- 発行日: 2026-07-24
- コンテナ形式: MAF v0.1 Resized Page Mode
- 経路拡張: `comic_reading_route` 1.0
- 正式経路: `grid_route_production_v2`
- 正式往復推論: `horizontal_sweep_production_panel_fusion_v2`

## 1. 適用範囲

本仕様は、`mafpack-rs`が生成する漫画用単一ファイルコンテナと、PCで事前推論したスマートフォン閲覧情報を定義する。Readerは重い機械学習を実行せず、Index JSONに格納された情報だけで通常表示、グリッド経路表示、横往復表示を実行できる。

未知の任意フィールドは無視しなければならない。経路拡張を解釈できないReaderもページ画像を表示できなければならない。

## 2. 物理ファイル構造

```text
offset 0
+------------------------------------+
| Fixed Header Area                  | 4096 bytes
+------------------------------------+
| Primary Index JSON                 | header.index_size bytes
+------------------------------------+
| Page Image Chunks                  |
+------------------------------------+
| Backup Index JSON                  | header.backup_index_size bytes
+------------------------------------+
EOF
```

MAFはZIPではない。整数バイトオーダーはヘッダーJSON長の`u32 little-endian`だけに適用される。

### 2.1 固定ヘッダー

| 範囲 | 内容 |
|---|---|
| byte 0..8 | Magic `4D 41 46 30 2E 31 0A 00` |
| byte 8..12 | Header JSON byte length、u32 little-endian |
| byte 12..N | UTF-8 Header JSON |
| byte N..4096 | zero padding |

MagicのASCII表現は`MAF0.1\n\0`である。Header JSON長は4084 bytes以下でなければならない。

### 2.2 Header JSON

必須フィールドは`format`、`version`、`header_size`、`index_offset`、`index_size`、`data_offset`、`backup_index_offset`、`backup_index_size`、`page_count`である。

```json
{
  "format": "MAF",
  "version": "0.1",
  "header_size": 4096,
  "index_offset": 4096,
  "index_size": 12448,
  "data_offset": 16544,
  "backup_index_offset": 546455,
  "backup_index_size": 12448,
  "page_count": 2
}
```

## 3. Primary Index

Primary Indexは非圧縮UTF-8 JSONである。Backup IndexはPrimary Indexとbyte単位で一致しなければならない。Index JSONの実装上限は64 MiBである。

### 3.1 Top-Level

```json
{
  "format": "MAF",
  "version": "0.1",
  "mode": "resized_page",
  "tiling": false,
  "created_by": "mafpack-rs",
  "source": "book.zip",
  "metadata": {},
  "page_count": 180,
  "preset": {},
  "prefetch": {},
  "extensions": {
    "comic_reading_route": "1.0"
  },
  "reading_route": {},
  "pages": []
}
```

`pages`配列順が正準ページ順である。`source`は表示・監査用であり、Readerは信頼済みファイルパスとして扱ってはならない。

### 3.2 Book Metadata

`metadata`は`title`、`author`、`language`、`reading_direction`、`generator`を保持する。`reading_direction`は`rtl`、`ltr`、`vertical`のいずれかである。

### 3.3 Page Entry

各ページは最低限`id`、`index`、`source`、`resize`、`image`を持つ。経路付きページは`guide`も必須である。

```json
{
  "id": "p0001",
  "index": 0,
  "source_name": "001.jpg",
  "source": {
    "width": 1354,
    "height": 1920,
    "format": "jpg"
  },
  "image": {
    "codec": "jpeg",
    "offset": 16544,
    "size": 314563,
    "width": 1354,
    "height": 1920,
    "quality": 38,
    "sha256": "64 lowercase hexadecimal characters"
  },
  "guide": {}
}
```

対応コーデックは`avif`、`webp`、`jpeg`、`png`である。`image.sha256`は格納された画像チャンクbytesのSHA-256であり、経路付きMAFでは必須である。

## 4. Comic Reading Route拡張

トップレベルに次を格納する。

```json
{
  "extensions": {
    "comic_reading_route": "1.0"
  },
  "reading_route": {
    "schema_version": "1.0",
    "coordinate_system": "normalized_top_left",
    "bbox_format": "xyxy",
    "reference_viewport_points": [390, 844],
    "default_zoom_multiplier": 2.0,
    "reading_direction": "rtl",
    "profile": "grid_route_production_v2",
    "model_versions": {
      "panel": "mask2former_integrated_v1",
      "order": "reading_order_integrated_v1",
      "candidate_postprocessing": "candidate_action_integrated_v1",
      "candidate_generator": "combined_onepage_frame_v3",
      "full_page_gate": "full_page_binary_v2",
      "row_boundary": "row34_boundary_heatmap_v3",
      "safe_row4_recovery": "row34_safe_recovery_v4",
      "grid_route": "grid_route_ranker_schema_1.6",
      "horizontal_sweep": "horizontal_sweep_production_panel_fusion_v2",
      "horizontal_sweep_base": "horizontal_sweep_row_fusion_v1"
    }
  }
}
```

座標原点は左上、Xは右方向、Yは下方向で、正規化範囲は0.0から1.0である。bboxは`[x1,y1,x2,y2]`である。

## 5. Page Guide

`guide.schema_version`は`1.1`である。`mode`は`guided`、`page`、`manual`のいずれかとする。

- `guided`: `steps`が1件以上必要
- `page`: ページ全体表示。`steps`は空
- `manual`: ユーザー修正済み経路

`bound_image_sha256`は同一ページの`image.sha256`と一致しなければならない。

### 5.1 Grid Route

`grid`は`[rows, columns]`であり、現行Productionは3列、3から5行を扱う。各stepの`unit_type`は`viewport_grid`、`segment_index`は1始まりである。

主なstepフィールド:

| Field | Type | Meaning |
|---|---|---|
| `step_id` | string | ページ内一意ID |
| `panel_order` | integer | 1始まり表示順 |
| `segment_index` | integer | 1始まり |
| `segment_count` | integer | 分割数 |
| `source_bbox_norm` | number[4] | 表示対象bbox |
| `center_norm` | number[2] | 画面中心 |
| `zoom_multiplier` | number | ページ幅フィットに対する倍率 |
| `confidence` | number | 0.0から1.0 |
| `transition` | object | durationとcurve |

## 6. Horizontal Sweep

スマートフォンの縦幅へ合わせて漫画ページを拡大し、下へ進みながら左右に往復する表示方式である。各ページの`guide.horizontal_sweep`へ格納する。

```json
{
  "schema_version": "1.0",
  "model_profile": "horizontal_sweep_production_panel_fusion_v2",
  "single_image": false,
  "round_trips": 1,
  "pass_count": 4,
  "start_anchor": "top_right",
  "end_anchor": "bottom_left",
  "confidence": 0.968787,
  "panel_fusion_applied": true,
  "production_panel_count": 5
}
```

### 6.1 必須規則

| 分類 | `single_image` | `round_trips` | `pass_count` | 動作 |
|---|---:|---:|---:|---|
| 1枚絵 | true | 0 | 1 | 移動せず全体表示 |
| 0往復 | false | 0 | 2 | 右上から左下 |
| 1往復 | false | 1 | 4 | 左右移動を1回追加 |
| 2往復 | false | 2 | 6 | 左右移動を2回追加 |
| 3往復 | false | 3 | 8 | 左右移動を3回追加 |

通常ページでは`pass_count = 2 * round_trips + 2`である。1枚絵だけは`pass_count = 1`とする。開始点は必ず`top_right`、終了点は必ず`bottom_left`である。

`round_trips`は現行モデルでは0から3である。将来のminor拡張で上限が増える可能性があるため、Readerは未知の非負整数を安全に扱うことが望ましい。

### 6.2 Readerでの軌跡生成

1. `single_image=true`なら全体表示し、移動しない。
2. 通常ページでは`pass_count`個の縦方向パスをページ上端から下端へ均等配置する。
3. 最初のアンカーは右上とする。
4. 各パスで左右端を交互に選ぶ。
5. 最後は必ず左下へ到達させる。
6. 偶数番号から奇数番号へつなぐ補助線はUIで非表示にしてよい。

MAFには往復回数を正準情報として格納する。補間点やアニメーション軌跡は端末のアスペクト比に応じてReaderが生成する。

## 7. 推論とフォールバック

正式往復推論はProduction v5の画像特徴、行数特徴、Productionコマ配置、アノテーション由来読み順特徴を融合する。コマ特徴が取得できない場合はProduction v5へフォールバックする。

固定test 502ページにおける1から3往復正解率は81.40%、±1往復以内は99.59%である。R comicGood holdoutの1から3往復正解率は87.06%である。

推論のGPUバッチは処理段階別に管理する。Mask2Formerコマ検出は最大4とし、失敗時は4、2、1の順で再試行する。後段モデルは利用者指定バッチを使用し、失敗時に段階的に縮小する。

## 8. Writer検証

Writerは少なくとも次を検証する。

1. Magic、Header JSON長、全offsetとsizeがファイル範囲内
2. `page_count == pages.length`
3. 画像チャンク同士が重複しない
4. 指定された`image.sha256`が実bytesと一致
5. Primary IndexとBackup Indexがbyte単位で一致
6. 経路付きページの`guide.bound_image_sha256 == image.sha256`
7. `guided`ならsteps非空、`page`ならsteps空
8. 正規化座標が有限値かつ0.0から1.0
9. `segment_index`が1始まり
10. Horizontal Sweepの`round_trips`、`single_image`、`pass_count`が整合

## 9. Readerフォールバック

- MAFまたは経路拡張を解釈できない: 通常ページ表示
- `guide`が不正: 当該ページだけ全体表示
- `horizontal_sweep`がない: `steps`によるグリッド表示
- Horizontal Sweepが不正: `steps`へフォールバック
- `steps`も不正: ページ全体表示
- 画像SHA-256不一致: 当該ページを破損として扱い、経路を使用しない

ガイド不正を理由に、正常な画像ページまで閲覧不能にしてはならない。

## 10. 更新と無劣化性

`mafpack add-routes`は画像チャンクを再圧縮せず、Primary Index、Backup Index、guideだけを再構築する。更新前後の画像チャンクSHA-256は一致しなければならない。

```powershell
mafpack.exe add-routes input.maf output.maf ^
  --comic-reading-root A:\comic_readingNum ^
  --reading-route-speech auto ^
  --reading-route-batch-size 16 ^
  --replace
```

GUI一括処理では、旧経路MAFと同名アーカイブがある場合、アーカイブ再変換より旧MAFの無劣化経路更新を優先する。出力名は`元ファイル名.routed.maf`とする。

## 11. セキュリティ

- HeaderとIndexの長さを検証してからメモリ確保する。
- offsetとsizeの加算はoverflowを検証する。
- `source`、`source_name`をファイルアクセスへ使用しない。
- JSON内へ画像、OCR全文、モデル重み、認証情報を格納しない。
- 不正な座標、巨大配列、重複step IDを拒否する。

## 12. 適合性チェックリスト

- MAF v0.1 Magicと4096-byte Headerを使用
- Primary/Backup Indexが同一
- `mode=resized_page`、`tiling=false`
- 全画像チャンクをデコード可能
- 経路付き画像にSHA-256が存在
- `comic_reading_route=1.0`
- `profile=grid_route_production_v2`
- Guide schema 1.1
- `horizontal_sweep_production_panel_fusion_v2`をモデル来歴へ記録
- 1枚絵と通常0往復を区別
- すべての往復経路が右上開始、左下終了
- 未対応Readerでも通常画像閲覧が可能

