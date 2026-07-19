# mafpack-rs

漫画ZIP/CBZまたは画像フォルダを、MAF v0.1 Resized Page Modeへ変換するRust製CLIです。
ページ単位の画像処理とAVIFエンコードをRayonで並列処理します。
任意で `A:\comic_readingNum` の学習済み推論を実行し、iPhone向け漫画ページ経路を同じMAFへ格納できます。

## 形式

- 1ページ = `image` チャンク1個
- 出力コーデックは `avif` / `webp` / `jpeg` / `png`
- タイル化なし
- 小さい画像は拡大しない
- 上限を超えた画像だけアスペクト比を維持して縮小
- ファイル配置は `Header -> Index -> image chunks -> Backup Index`
- Index内の各chunkに `codec` / `offset` / `size` / `width` / `height` を記録
- チェックサムは持たない
- 経路推論を有効にした場合だけ、Indexへ `comic_reading_route`、ページごとの `guide`、原画像／画像チャンクSHA-256を追加

## ビルド

Rust 1.88以降でビルドします。

```powershell
cargo build --release
```

## 使い方

GUIを起動:

```powershell
.\target\release\mafpack.exe
```

または:

```powershell
.\target\release\mafpack.exe gui
```

GUIでは対象フォルダを選ぶと、配下のサブフォルダまで再帰的にスキャンし、`.zip` / `.cbz` / `.rar` / `.cbr`、画像入りフォルダ、旧形式MAFをMAFへ変換します。旧形式MAFは `full` / `preview` / `thumbnail` を含むものだけを対象にし、既定では `book.updated.maf` のような別ファイルへ最新形式で保存します。成功した変換元だけを削除するチェック、一時中断/再開ボタン、コーデック選択、メタデータ入力もあります。
エンコード速度は `10` が最速、`1` が高圧縮です。既定は全体変換向けに `10` です。

`漫画ページ経路を推論してMAFへ格納する` を有効にすると、`production_inference_v1`のMask2Former、候補採否モデル、YOLO候補生成、コマ数モデル、統合読み順モデルを実行します。台詞検出は正式設定の`Production v1（auto）`が既定です。検証用途として`高速（非Production）`と`台詞補正なし`も選べます。推論中も進捗を表示し、GUI操作は応答します。経路推論は既定で無効です。

```powershell
.\target\release\mafpack.exe .\book.zip .\book.maf --preset manga_standard_resized --max-width 1440 --max-height 4096 --no-tiling
```

サブコマンド形式も使えます。

```powershell
.\target\release\mafpack.exe pack .\pages .\book.maf --preset manga_line_art_resized
```

漫画ページ経路も格納:

```powershell
.\target\release\mafpack.exe pack .\book.zip .\book.maf `
  --infer-reading-route `
  --comic-reading-root A:\comic_readingNum `
  --python python
```

MAFの検査:

```powershell
.\target\release\mafpack.exe inspect .\book.maf
```

JSONとして確認:

```powershell
.\target\release\mafpack.exe inspect .\book.maf --json
```

旧形式MAFを最新形式へ変換:

```powershell
.\target\release\mafpack.exe upgrade .\old.maf .\old.updated.maf --codec avif
```

## プリセット

- `manga_standard_resized`: image 1440x4096, yuv420, quality 38
- `manga_line_art_resized`: image 1440x4096, yuv444, quality 32
- `webtoon_resized`: image 1440x8192, yuv420, quality 36

## 主なオプション

- `--max-width <px>`: imageチャンクの最大幅
- `--max-height <px>`: imageチャンクの最大高さ
- `--resize-policy none|fit_width|fit_height|fit_max`
- `--resize-filter lanczos3|bicubic`
- `--sharpen none|light|medium`
- `--no-tiling`: 互換用。MAF v0.1 resized-page modeでは常にタイル化しません。
- `--no-validate`: 書き出し後のチェックサム検証を省略
- `--threads <n>`: 並列処理に使うスレッド数。省略時はRayon既定値
- `--encode-speed <1-10>`: AVIFエンコード速度。`10`が最速、`1`が高圧縮。既定値は`10`
- `--codec avif|webp|jpeg|png`: 出力チャンクの画像コーデック。既定値は`avif`
- `--title <text>`: メタデータのタイトル
- `--author <text>`: メタデータの作者
- `--language <tag>`: メタデータの言語。例: `ja`
- `--reading-direction rtl|ltr|vertical`: 読み方向。既定値は`rtl`
- `--infer-reading-route`: `comic_readingNum`でページ経路を推論してMAF Indexへ格納
- `--comic-reading-root <path>`: 推論プログラムのルート。既定値は`A:\comic_readingNum`
- `--python <path>`: 推論に使うPython。既定値は`python`
- `--reading-route-speech auto|heuristic|none`: 台詞検出。Production v1準拠の既定値は`auto`。`heuristic`は非Productionの高速検証用
- `--reading-route-batch-size <1-16>`: GPU推論バッチ。既定値は`1`。RTX 4080での検証では`1`が最速

## 漫画ページ経路推論

必要条件:

- `A:\comic_readingNum` に学習済みモデルが配置されていること
- Pythonから `torch`、`transformers`、`timm`、Pillowを読み込めること
- 実用速度のためCUDA対応GPUを推奨

MAF変換時は、向き補正が不要なJPEG/PNG/WebPを再エンコードせず推論へ渡します。EXIF orientationの適用が必要な画像やその他の形式だけ一時PNGへ正規化するため、推論座標とMAFのページ座標は一致します。推論器にはMAF経路生成に必要なunits JSONだけを書き出させ、中間マスク出力は省略します。候補採否にはProduction v1の`candidate_action_integrated_v1`と`combined_onepage_frame_v3`を使用します。

推論結果は入力ページ、推論ブリッジ、使用モデル、台詞検出モード、GPUバッチをキーにして`A:\comic_readingNum\.cache\maf_reading_routes`へ保存します。同じ書籍と設定の再変換では経路推論を再利用し、入力・モデル・実装・モード・バッチのいずれかが変わると自動的に再推論します。推論後は次をIndexへ保存します。

- `extensions.comic_reading_route = "1.0"`
- 書籍単位の`reading_route`メタデータ
- ページ単位の`guide.mode`、fallback reason、quality、`steps`
- 正規化された中心、bbox、polygon、attention boxes
- 端末幅から再計算する`zoom_multiplier`
- 原画像と格納画像のSHA-256

低信頼、重複候補、単一コマ、ページ絵などは無理にコマ送りせず、`guide.mode = "page"`として安全なページ全体表示へフォールバックします。Production v1の候補採否モデルは実際の最終候補へ適用します。

### `test.zip`での速度検証

249ページ、約262 MBの`test.zip`をRTX 4080で検証した結果です。JPEG出力、リサイズなし、GPUバッチ1を使用しています。

- Production v1 release版の初回MAF変換: 557.26秒（経路推論部分553.46秒、出力70.45 MiB）
- 同じ入力の再変換: 2.51秒（経路キャッシュを再利用）
- `guide.mode = "guided"`: 52ページ
- 安全なページ全体フォールバック: 197ページ
- 初回は未キャッシュ231ページを1回のProduction v1 NDLOCR起動で処理

MAF内のモデル情報が`mask2former_integrated_v1`、`candidate_action_integrated_v1`、`combined_onepage_frame_v3`、`reading_order_integrated_v1`であることも`inspect --json`で確認しています。

詳細形式は`MAF_READING_ROUTE_PROFILE_SPEC.md`を参照してください。

## テスト

```powershell
cargo test
```
