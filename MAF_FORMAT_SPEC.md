# MAF v0.1 Resized Page Mode 仕様書

この文書は `mafpack-rs` が生成する MAF v0.1 ファイルを、iPhone / iPad アプリで読み込むための実装仕様です。

対象実装: `mafpack-rs` current implementation  
対象モード: `resized_page`  
画像コーデック: AVIF still image  
文字コード: JSON は UTF-8  
整数バイトオーダー: ヘッダー長のみ little-endian

## 1. 目的

MAF は漫画ページを高速に表示するための単一ファイルコンテナです。1ページごとに以下3種類の AVIF 画像を持ちます。

- `thumbnail`: 一覧、ページジャンプ、サムネイル用
- `preview`: 先読み、低解像度表示、通信/IO削減用
- `full`: 本文表示用

ファイル全体は ZIP ではありません。先頭固定長ヘッダー、JSON Index、画像バイナリ、バックアップ Index を順に配置します。

## 2. ファイル全体構造

```text
offset 0
+-------------------------------+
| Fixed Header Area             | 4096 bytes
+-------------------------------+
| Primary Index JSON            | header.index_size bytes
+-------------------------------+
| Image Chunks                  | thumbnail/preview/full AVIF chunks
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

現在の実装では `header.index_offset` は常に `4096` です。ただし reader はヘッダー値を優先してください。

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

Header JSON は以下のフィールドを持ちます。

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
  "page_count": 249,
  "checksum": "sha256:244a398f1098f75805e3b9f667b10a109e679ffa028f71e0dd1c2b7a9deba1bb"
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
| `checksum` | string | yes | SHA-256 of Primary Index JSON bytes, prefixed by `sha256:` |

## 4. Primary Index JSON

Primary Index は UTF-8 JSON です。Header の `index_offset` から `index_size` bytes を読みます。

Header の `checksum` は、この Primary Index JSON の raw bytes に対する SHA-256 です。JSON を parse して再 serialize した bytes では検証してはいけません。

### 4.1 Top-Level Schema

```json
{
  "format": "MAF",
  "version": "0.1",
  "mode": "resized_page",
  "tiling": false,
  "created_by": "mafpack-rs",
  "source": "C:\\path\\book.zip",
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
| `page_count` | number | yes | Number of pages |
| `preset` | object | yes | Encoding preset metadata |
| `prefetch` | object | yes | Reader hint |
| `pages` | array | yes | Page entries, natural sort order |

Reader must use `pages` order as the canonical reading order. `page.index` should match its array index, but the array order should still be authoritative if a tolerant reader is desired.

## 5. Preset Metadata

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
    "width": 720,
    "quality": 45
  },
  "thumbnail": {
    "width": 240,
    "quality": 50
  }
}
```

Known preset names:

- `manga_standard_resized`: full max `1440x4096`, `yuv420`, quality `38`
- `manga_line_art_resized`: full max `1440x4096`, `yuv444`, quality `32`
- `webtoon_resized`: full max `1440x8192`, `yuv420`, quality `36`

This metadata is informational for readers. The actual chunk dimensions, offsets, and sizes in each page entry are authoritative.

## 6. Prefetch Metadata

Example:

```json
{
  "forward_pages": 3,
  "backward_pages": 1,
  "preview_first": true,
  "max_memory_mb": 256
}
```

Recommended iPhone behavior:

- Load current page `full`.
- Preload next `forward_pages` pages as `preview` or `thumbnail`.
- Keep previous `backward_pages` pages in memory if memory pressure allows.
- Use `preview` first for fast display, then replace with `full`.
- Treat `max_memory_mb` as a soft hint, not a strict allocation request.

## 7. Page Entry Schema

Each `pages[]` entry has this structure.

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

### 7.1 Source Object

```json
{
  "width": 1057,
  "height": 1500,
  "format": "jpg"
}
```

`source.width` and `source.height` are measured after source decode/orientation handling in the writer. `source.format` is the original file extension-like format string.

### 7.2 Resize Object

```json
{
  "applied": true,
  "policy": "fit_max",
  "max_width": 1440,
  "max_height": 4096,
  "filter": "lanczos3",
  "sharpen": "light",
  "output_width": 1092,
  "output_height": 4096
}
```

Known values:

- `policy`: `none`, `fit_width`, `fit_height`, `fit_max`
- `filter`: `lanczos3`, `bicubic`
- `sharpen`: `none`, `light`, `medium`

Reader should not repeat resizing based on this object. Use the chunk dimensions and decode the selected chunk.

## 8. Chunk Metadata

Each page has three chunks: `thumbnail`, `preview`, and `full`.

Common fields:

```json
{
  "codec": "avif",
  "offset": 221196,
  "size": 21898,
  "width": 240,
  "height": 340,
  "quality": 50,
  "checksum": "sha256:35c33893987b37cae57e0dbe689256d537cb6e04b8850767a60c8d6faf1204cf"
}
```

`full` additionally has:

```json
{
  "bit_depth": 8,
  "chroma": "yuv420"
}
```

| Field | Type | Required | Meaning |
|---|---:|---:|---|
| `codec` | string | yes | Current value is `avif` |
| `offset` | number | yes | Absolute byte offset from file start |
| `size` | number | yes | Chunk byte length |
| `width` | number | yes | Decoded pixel width |
| `height` | number | yes | Decoded pixel height |
| `quality` | number | yes | Encoder quality metadata |
| `checksum` | string | yes | SHA-256 of raw chunk bytes, prefixed by `sha256:` |
| `bit_depth` | number | full only | Current full image bit depth, `8` |
| `chroma` | string | full only | `yuv420` or `yuv444` metadata |

Chunk bytes are standalone AVIF image files. To decode a chunk, read exactly `size` bytes from `offset` and pass those bytes to an AVIF decoder.

## 9. Page Ordering

When the writer reads ZIP/CBZ/image folders, it sorts source pages by natural order using lowercased source names.

Example order:

```text
page1.png
page2.png
page10.png
```

The generated `pages[]` array is already sorted. iPhone readers do not need to re-sort.

## 10. Integrity Validation

Recommended validation levels:

### 10.1 Minimal Open Validation

Perform this before showing the book:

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

### 10.2 Strong Validation

Perform on import, cache creation, or debug builds:

1. Hash Primary Index raw bytes and compare `header.checksum`.
2. Read Backup Index and confirm it byte-equals Primary Index.
3. For each page and each role, confirm `offset + size <= file_size`.
4. Hash every chunk and compare its `checksum`.

### 10.3 Runtime Validation

For normal reading, hashing every page on demand can be expensive. A practical iPhone reader can:

- Fully validate on import if the file is copied into app storage.
- On page decode failure, retry using `preview`, then `thumbnail`, then report the page as corrupt.
- In debug mode, verify chunk checksum before decode.

## 11. Reader Algorithm

Pseudo-code:

```text
open file
read 4096 bytes at offset 0
verify magic "MAF0.1\n\0"
read u32 little-endian header_json_length at offset 8
decode JSON bytes 12..12+header_json_length as Header

read header.index_size bytes at header.index_offset
sha256 those bytes and compare header.checksum
parse Index JSON

for page in index.pages:
    choose role:
        thumbnail for grid
        preview for fast first paint
        full for final display
    chunk = page[role]
    read chunk.size bytes at chunk.offset
    optionally verify chunk.checksum
    decode AVIF
    display
```

## 12. iPhone / Swift Implementation Notes

### 12.1 File Access

Use `FileHandle` for local files:

```swift
let handle = try FileHandle(forReadingFrom: url)
try handle.seek(toOffset: offset)
let data = try handle.read(upToCount: length)
```

For large files, avoid loading the entire MAF into memory. Read only:

- 4096 bytes for header
- `index_size` bytes for Index
- selected image chunk bytes for visible pages

### 12.2 JSON Types

Use `Decodable` structs. Offsets and sizes should be `UInt64` for file positions. When passing length to `Data` or read APIs, bounds-check and convert to `Int` only after confirming the value fits.

Recommended Swift types:

```swift
struct MAFHeader: Decodable {
    let format: String
    let version: String
    let header_size: UInt64
    let index_offset: UInt64
    let index_size: UInt64
    let data_offset: UInt64
    let backup_index_offset: UInt64
    let backup_index_size: UInt64
    let page_count: Int
    let checksum: String
}

struct MAFChunk: Decodable {
    let codec: String
    let offset: UInt64
    let size: UInt64
    let width: Int
    let height: Int
    let quality: Int
    let checksum: String
    let bit_depth: Int?
    let chroma: String?
}
```

Swift property names can either match snake_case directly or use `CodingKeys`.

### 12.3 AVIF Decode

MAF chunks are AVIF still images. On Apple platforms, prefer Image I/O / `CGImageSource` when the target OS supports AVIF. Apple documents `CGImageSource` as the Image I/O API for reading image data, and Safari/Image I/O support for modern formats including AVIF has existed on recent Apple OS releases.

Recommended decoder strategy:

1. Try `CGImageSourceCreateWithData`.
2. Try `CGImageSourceCreateImageAtIndex(source, 0, options)`.
3. If decode fails and older OS support matters, use a bundled AVIF decoder such as libavif.
4. Cache decoded `UIImage`/`CGImage` only for visible and nearby pages.

Do not assume animated AVIF support. MAF v0.1 stores still images only.

### 12.4 Display Strategy

Recommended page load flow:

1. Decode `preview` immediately when navigating to a page.
2. Start `full` decode on a background task.
3. Swap preview to full when ready.
4. Keep `thumbnail` for page grid and scrubber.
5. Cancel background decodes when the user turns pages quickly.

### 12.5 Memory Pressure

For manga pages, full images can be large after decode. A `1057x1500` RGBA page is about 6.0 MB decoded. A `1440x4096` RGBA page is about 22.5 MB decoded.

Keep compressed chunks on disk and decode on demand. Under memory pressure:

- Drop full images first.
- Keep thumbnails if possible.
- Re-decode from chunk bytes when needed.

## 13. HTTP / Range Request Compatibility

MAF can be streamed from a server if HTTP range requests are available.

Recommended sequence:

1. Request bytes `0-4095`.
2. Parse Header.
3. Request `index_offset..index_offset+index_size-1`.
4. Request selected chunks by absolute byte range.

Because chunk offsets are absolute from file start, no central directory or ZIP parsing is required.

## 14. Error Handling

Reader should define these errors:

- Invalid magic
- Header JSON length out of range
- Header JSON parse failed
- Unsupported version
- Unsupported mode
- Index range outside file
- Index checksum mismatch
- Page count mismatch
- Chunk range outside file
- Chunk checksum mismatch
- Unsupported codec
- AVIF decode failed

For UI:

- If `full` fails, fallback to `preview`.
- If `preview` fails, fallback to `thumbnail`.
- If all variants fail, show a page error placeholder.

## 15. Security Requirements

Treat MAF as untrusted input.

- Never trust offsets or sizes without checking file bounds.
- Reject `offset + size` overflow.
- Limit JSON sizes. Header JSON must be under 4084 bytes. Index size should be bounded by app policy.
- Decode images off the main thread.
- Do not execute or resolve `source` / `source_name` as filesystem paths.
- Use `source_name` only for display/debug.

## 16. Current Writer Behavior

`mafpack-rs` currently performs these operations:

- Accepts image folders, `.zip`, and `.cbz`.
- Supports source images: `jpg`, `jpeg`, `png`, `webp`, `bmp`, `tif`, `tiff`, `avif`.
- Applies EXIF orientation when present.
- Does not upscale small images.
- Resizes only when the chosen policy and max dimensions require it.
- Creates `thumbnail`, `preview`, and `full` AVIF chunks for every page.
- Writes primary and backup Index JSON.
- Stores SHA-256 checksums for the Index and every chunk.

## 17. Forward Compatibility Rules

For v0.1 readers:

- Must require `format == "MAF"`.
- Must support `version == "0.1"`.
- Must support `mode == "resized_page"`.
- Must support `tiling == false`.
- Must support `codec == "avif"`.
- Should ignore unknown JSON fields.
- Should reject unknown required modes/codecs.

Future MAF versions may add:

- Tiled pages
- Additional codecs
- Text layers
- Metadata such as title/author
- Encryption or compression for Index

To remain forward-compatible, do not fail only because an unknown optional field exists.

## 18. Minimal Swift Read Skeleton

```swift
func readMAFHeader(from handle: FileHandle) throws -> MAFHeader {
    try handle.seek(toOffset: 0)
    guard let headerArea = try handle.read(upToCount: 4096),
          headerArea.count == 4096 else {
        throw MAFError.truncatedHeader
    }

    let magic = Array(headerArea.prefix(8))
    guard magic == [0x4d, 0x41, 0x46, 0x30, 0x2e, 0x31, 0x0a, 0x00] else {
        throw MAFError.invalidMagic
    }

    let lengthBytes = headerArea[8..<12]
    let jsonLength = lengthBytes.enumerated().reduce(UInt32(0)) { value, item in
        value | UInt32(item.element) << UInt32(item.offset * 8)
    }
    guard jsonLength <= 4084 else {
        throw MAFError.invalidHeaderLength
    }

    let jsonStart = 12
    let jsonEnd = jsonStart + Int(jsonLength)
    let jsonData = headerArea[jsonStart..<jsonEnd]
    return try JSONDecoder().decode(MAFHeader.self, from: jsonData)
}
```

## 19. Test Fixture

The current workspace contains this test input:

```text
C:\Users\oreno\Documents\MAF\test.zip
```

Observed fixture facts:

- Image pages: 249
- Typical source page: `1057x1500`
- Normal preset output tested successfully as `target\test-output\test-full-default-speed10.maf`
- Small output test with `--max-width 320 --max-height 800` also tested successfully

## 20. Reference Commands

Create MAF:

```powershell
.\target\release\mafpack.exe pack .\test.zip .\test.maf --encode-speed 10
```

Inspect MAF:

```powershell
.\target\release\mafpack.exe inspect .\test.maf
```

Inspect as JSON:

```powershell
.\target\release\mafpack.exe inspect .\test.maf --json
```

