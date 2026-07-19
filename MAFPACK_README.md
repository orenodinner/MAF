# mafpack-rs

漫画ZIP/CBZまたは画像フォルダを、MAF v0.1 Resized Page Modeへ変換するRust製CLIです。
ページ単位の画像処理とAVIFエンコードをRayonで並列処理します。

## 形式

- 1ページ = `image` チャンク1個
- 出力コーデックは `avif` / `webp` / `jpeg` / `png`
- タイル化なし
- 小さい画像は拡大しない
- 上限を超えた画像だけアスペクト比を維持して縮小
- ファイル配置は `Header -> Index -> image chunks -> Backup Index`
- Index内の各chunkに `codec` / `offset` / `size` / `width` / `height` を記録
- チェックサムは持たない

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

```powershell
.\target\release\mafpack.exe .\book.zip .\book.maf --preset manga_standard_resized --max-width 1440 --max-height 4096 --no-tiling
```

サブコマンド形式も使えます。

```powershell
.\target\release\mafpack.exe pack .\pages .\book.maf --preset manga_line_art_resized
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

## テスト

```powershell
cargo test
```
