# MAF v0.1 Resized Page Mode 仕様書

この文書は `mafpack-rs` が生成する MAF v0.1 ファイルを、iPhone / iPad アプリや他のビューアで読み込むための実装仕様です。

対象モード: `resized_page`  
Index形式: 非圧縮 UTF-8 JSON  
対応チャンクコーデック: `avif`, `webp`, `jpeg`, `png`  
チェックサム: なし  
整数バイトオーダー: ヘッダーJSON長のみ little-endian

## 1. 目的

MAF は漫画ページを高速に表示するための単一ファイルコンテナです。1ページごとに以下3種類の画像チャンクを持ちます。

- `thumbnail`: 一覧、ページジャンプ、サムネイル用
- `preview`: 先読み、低解像度表示、通信/IO削減用
- `full`: 本文表示用

ファイル全体は ZIP ではありません。先頭固定長ヘッダー、非圧縮 JSON Index、画像バイナリ、バックアップ JSON Index を順に配置します。

## 2. ファイル全体構造

```text
offset 0
+-------------------------------+
| Fixed Header Area             | 4096 bytes
+-------------------------------+
| Primary Index JSON            | header.index_size bytes
+-------------------------------+
| Image Chunks                  | thumbnail/preview/full chunks
+-------------------------------+
| Backup Index JSON             | header.backup_index_size bytes
+-------------------------------+
EOF
```

各領域の位置は固定値とヘッダー JSON で決まります。

- Header Area: 常に `0..4096`
- Primary Index: `header.index_offset..header.index_offset + header.index_size`
- Image Chunks: `header.data_offset..header.backup_index_offset`
- Backup Index: `header.backup_index_offset..header.backup_index_offset + header.backup_index_size`

現在の writer は `header.index_offset == 4096` を出力します。reader は固定値に依存せず、ヘッダー値を優先してください。

## 3. Fixed Header Area

Header Area は 4096 bytes 固定です。

```text
byte 0..8       magic bytes
byte 8..12      header_json_length: u32 little-endian
byte 12..N      header JSON UTF-8
byte N..4096    zero padding
```

### 3.1 Magic Bytes

Magic は次の 8 bytes です。

```text
4D 41 46 30 2E 31 0A 00
```

ASCII 表現:

```text
MAF0.1\n\0
```

Magic が一致しない場合、MAF v0.1 として扱ってはいけません。

### 3.2 Header JSON Length

Magic 直後の 4 bytes は、Header JSON payload の長さです。

- 型: unsigned 32-bit integer
- エンディアン: little-endian
- 値の意味: byte 12 から始まる JSON の byte length

`header_json_length` は `4096 - 8 - 4 = 4084` bytes 以下でなければなりません。

### 3.3 Header JSON Schema

```json
{
  "format": "MAF",
  "version": "0.1",
  "header_size": 4096,
  "index_offset": 4096,
  "index_size": 217100,
  "data_offset": 221196,
  "backup_index_offset": 79861850,
  "backup_index_size": 217100,
  "page_count": 249
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `format` | string | yes | Must be `MAF` |
| `version` | string | yes | Current version is `0.1` |
| `header_size` | number | yes | Fixed header area size. Must be `4096` for v0.1 |
| `index_offset` | number | yes | Primary Index JSON byte offset |
| `index_size` | number | yes | Primary Index JSON byte length |
| `data_offset` | number | yes | First image chunk byte offset |
| `backup_index_offset` | number | yes | Backup Index JSON byte offset |
| `backup_index_size` | number | yes | Backup Index JSON byte length |
| `page_count` | number | yes | Number of pages |

MAF v0.1 does not store header or chunk checksums.

## 4. Primary Index JSON

Primary Index は非圧縮 UTF-8 JSON です。Header の `index_offset` から `index_size` bytes を読みます。

### 4.1 Top-Level Schema

```json
{
  "format": "MAF",
  "version": "0.1",
  "mode": "resized_page",
  "tiling": false,
  "created_by": "mafpack-rs",
  "source": "C:\\path\\book.zip",
  "metadata": {},
  "page_count": 249,
  "preset": {},
  "prefetch": {},
  "pages": []
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `format` | string | yes | Must be `MAF` |
| `version` | string | yes | Must be compatible with `0.1` |
| `mode` | string | yes | Current mode is `resized_page` |
| `tiling` | boolean | yes | Always `false` in v0.1 |
| `created_by` | string | yes | Generator name |
| `source` | string | yes | Original source path at generation time. Display/debug only |
| `metadata` | object | yes | Book-level metadata |
| `page_count` | number | yes | Number of pages |
| `preset` | object | yes | Encoding preset metadata |
| `prefetch` | object | yes | Reader hint |
| `pages` | array | yes | Page entries, natural sort order |

Reader must use `pages` array order as the canonical reading order.

## 5. Metadata

Example:

```json
{
  "title": "Sample Book",
  "author": "Author Name",
  "language": "ja",
  "reading_direction": "rtl",
  "generator": {
    "name": "mafpack-rs",
    "version": "0.1.0"
  }
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `title` | string | yes | Book title. Writer falls back to input file/folder stem |
| `author` | string or null | no | Author/creator |
| `language` | string or null | no | BCP 47 language tag, e.g. `ja`, `en` |
| `reading_direction` | string | yes | `rtl`, `ltr`, or `vertical` |
| `generator` | object | yes | Generator metadata |

`source` and `source_name` must not be treated as trusted filesystem paths. Use them only for display/debug.

## 6. Preset Metadata

Example:

```json
{
  "name": "manga_standard_resized",
  "resize": {
    "enabled": true,
    "max_width": 1440,
    "max_height": 4096,
    "policy": "fit_max",
    "filter": "lanczos3",
    "sharpen": "light"
  },
  "full": {
    "codec": "avif",
    "quality": 38,
    "bit_depth": 8,
    "chroma": "yuv420"
  },
  "preview": {
    "codec": "avif",
    "width": 720,
    "quality": 45
  },
  "thumbnail": {
    "codec": "avif",
    "width": 240,
    "quality": 50
  }
}
```

Known preset names:

- `manga_standard_resized`: full max `1440x4096`, quality `38`
- `manga_line_art_resized`: full max `1440x4096`, quality `32`
- `webtoon_resized`: full max `1440x8192`, quality `36`

This metadata is informational for readers. The actual chunk dimensions, offsets, sizes, and codecs in each page entry are authoritative.

## 7. Prefetch Metadata

Example:

```json
{
  "forward_pages": 3,
  "backward_pages": 1,
  "preview_first": true,
  "max_memory_mb": 256
}
```

Recommended reader behavior:

- Decode `preview` first for fast page display.
- Replace with `full` when ready.
- Use `thumbnail` for grids/scrubbers.
- Treat `max_memory_mb` as a soft hint.

## 8. Page Entry Schema

```json
{
  "id": "p0001",
  "index": 0,
  "label": "1",
  "type": "page",
  "source_name": "001.jpg",
  "source": {
    "width": 1057,
    "height": 1500,
    "format": "jpg"
  },
  "resize": {
    "applied": false,
    "policy": "fit_max",
    "max_width": 1440,
    "max_height": 4096,
    "filter": "lanczos3",
    "sharpen": "light",
    "output_width": 1057,
    "output_height": 1500
  },
  "thumbnail": {},
  "preview": {},
  "full": {}
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `id` | string | yes | Page identifier, currently `p0001` style |
| `index` | number | yes | Zero-based page index |
| `label` | string | yes | Human page label |
| `type` | string | yes | Current value is `page` |
| `source_name` | string | yes | Original filename/path inside source |
| `source` | object | yes | Original decoded image metadata |
| `resize` | object | yes | Resize operation metadata |
| `thumbnail` | object | yes | Thumbnail chunk metadata |
| `preview` | object | yes | Preview chunk metadata |
| `full` | object | yes | Full image chunk metadata |

## 9. Chunk Metadata

Each page has three chunks: `thumbnail`, `preview`, and `full`.

```json
{
  "codec": "webp",
  "offset": 221196,
  "size": 21898,
  "width": 240,
  "height": 340,
  "quality": 50
}
```

`full` chunks encoded as AVIF additionally include:

```json
{
  "bit_depth": 8,
  "chroma": "yuv420"
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `codec` | string | yes | `avif`, `webp`, `jpeg`, or `png` |
| `offset` | number | yes | Absolute byte offset from file start |
| `size` | number | yes | Chunk byte length |
| `width` | number | yes | Decoded pixel width |
| `height` | number | yes | Decoded pixel height |
| `quality` | number | yes | Encoder quality/preset metadata |
| `bit_depth` | number | AVIF full only | Current AVIF full image bit depth, `8` |
| `chroma` | string | AVIF full only | `yuv420` or `yuv444` metadata |

Chunk bytes are standalone image files of the declared codec. To decode a chunk, read exactly `size` bytes from `offset` and pass those bytes to the matching decoder.

## 10. Supported Codecs

MAF v0.1 readers should support:

- `avif`: AVIF still image
- `webp`: WebP still image
- `jpeg`: JPEG baseline-compatible still image
- `png`: PNG still image

Writers may choose one codec for every chunk in a file. Readers must check the `codec` field per chunk and should not assume a single global codec.

## 11. Page Ordering

The generated `pages[]` array is already sorted. Reader apps must not re-sort unless they intentionally expose an alternate sort mode.

## 12. Validation

Because MAF v0.1 has no checksums, validation is structural.

### 12.1 Minimal Open Validation

1. Check magic bytes.
2. Read Header JSON length.
3. Parse Header JSON.
4. Confirm `format == "MAF"`.
5. Confirm `version == "0.1"` or a compatible version.
6. Confirm `header_size == 4096`.
7. Confirm index range is inside file size.
8. Read and parse Primary Index JSON.
9. Confirm `index.page_count == header.page_count`.
10. Confirm `pages.count == header.page_count`.

### 12.2 Strong Structural Validation

1. Confirm Backup Index byte-equals Primary Index.
2. For each page and role, confirm `offset + size <= file_size`.
3. Confirm `codec` is supported.
4. Optionally decode each chunk once during import/cache creation.

## 13. Reader Algorithm

```text
open file
read 4096 bytes at offset 0
verify magic "MAF0.1\n\0"
read u32 little-endian header_json_length at offset 8
decode JSON bytes 12..12+header_json_length as Header

read header.index_size bytes at header.index_offset
parse Index JSON
optionally read backup_index and compare with primary Index bytes

for page in index.pages:
    choose role:
        thumbnail for grid
        preview for fast first paint
        full for final display
    chunk = page[role]
    verify chunk.offset + chunk.size is inside file
    read chunk.size bytes at chunk.offset
    decode according to chunk.codec
    display
```

## 14. iPhone / Swift Notes

Use `FileHandle` and read only the ranges needed:

- 4096 bytes for header
- `index_size` bytes for Index
- selected image chunk bytes for visible pages

Offsets and sizes should be represented as `UInt64`. Convert to `Int` only after bounds checks.

Recommended decode strategy:

1. Try platform image decoding for `jpeg`, `png`, `webp`, and `avif`.
2. If AVIF/WebP support is insufficient on the target OS, bundle a decoder such as libavif/libwebp.
3. Decode images off the main thread.
4. Cache decoded images only for visible and nearby pages.

## 15. HTTP / Range Request Compatibility

MAF can be streamed from a server if HTTP range requests are available.

1. Request bytes `0-4095`.
2. Parse Header.
3. Request `index_offset..index_offset+index_size-1`.
4. Request selected chunks by absolute byte range.

No ZIP central directory is required.

## 16. Error Handling

Reader should define these errors:

- Invalid magic
- Header JSON length out of range
- Header JSON parse failed
- Unsupported version
- Unsupported mode
- Index range outside file
- Page count mismatch
- Chunk range outside file
- Unsupported codec
- Image decode failed

For UI:

- If `full` fails, fallback to `preview`.
- If `preview` fails, fallback to `thumbnail`.
- If all variants fail, show a page error placeholder.

## 17. Security Requirements

Treat MAF as untrusted input.

- Never trust offsets or sizes without checking file bounds.
- Reject `offset + size` overflow.
- Bound Index JSON size by app policy.
- Decode images off the main thread.
- Do not execute or resolve `source` / `source_name` as filesystem paths.
- Use `source` / `source_name` only for display/debug.

## 18. Forward Compatibility Rules

For v0.1 readers:

- Must require `format == "MAF"`.
- Must support `version == "0.1"`.
- Must support `mode == "resized_page"`.
- Must support `tiling == false`.
- Must support `codec` values: `avif`, `webp`, `jpeg`, `png`.
- Should ignore unknown optional JSON fields.
- Should reject unknown required modes/codecs.

Future versions may add tiled pages, text layers, richer metadata, compressed Index variants, or optional integrity manifests.

## 19. Reference Commands

Create AVIF MAF:

```powershell
.\target\release\mafpack.exe pack .\test.zip .\test.maf --codec avif --title "Sample" --language ja --reading-direction rtl
```

Create WebP MAF:

```powershell
.\target\release\mafpack.exe pack .\test.zip .\test-webp.maf --codec webp
```

Inspect MAF:

```powershell
.\target\release\mafpack.exe inspect .\test.maf --json
```

