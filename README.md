# duckdb-barcode

**Barcode / QR-code decode and generation, in SQL.** Point it at an image BLOB
to read the symbol and its payload, or hand it text to produce a scannable PNG
— all round-trippable in one query: `decode_barcode(generate_qr('hi'))` = `'hi'`.

Built as a DuckDB **loadable extension** (C extension API, `quack-rs` binding
layer). Decoding and encoding use **`rxing` 0.9.3** (a pure-Rust ZXing port —
QR, Aztec, Data Matrix, PDF417, EAN/UPC, Code-128/39/93, ITF, Codabar, …);
image containers (PNG/JPEG/GIF/BMP/WebP) are read/written by the **`image`**
crate. Untrusted image bytes are guarded against image bombs (dimension + pixel
caps checked at the header stage, before any pixels are allocated), and decode
failures surface as `NULL`, never a crash.

Migrated from [Query-farm/vgi-barcode](https://github.com/Query-farm/vgi-barcode).

## Functions

| Function | Returns | Description |
|---|---|---|
| `decode_barcode(image BLOB)` | `VARCHAR` | Decoded payload of the **first** barcode/QR found. `NULL` if the blob is not a decodable image or has no symbol. |
| `barcode_format(image BLOB)` | `VARCHAR` | Canonical ZXing name of the first symbol (`QR_CODE`, `EAN_13`, `CODE_128`, …). `NULL` as above. |
| `generate_qr(text[, size_px])` | `BLOB` (PNG) | Encode `text` as a square QR-code PNG. `size_px` defaults to 256, must be ≤ 4096 (else a SQL error). |
| `generate_barcode(text, format[, size_px])` | `BLOB` (PNG) | Encode `text` in `format` (`EAN_13`, `CODE_128`, …). 2D symbologies → square, 1D → wide. Unknown format / bad payload → SQL error. |
| `decode_barcodes(image BLOB)` | table: `seq, format, text` | **Every** barcode found in the image (multi-detect). `NULL`/undecodable blob → zero rows. |
| `barcode_formats()` | table: `format` | The 13 canonical symbologies advertised as decodable/generatable. |

`size_px` / `format` are **constant** arguments (bind-time). The `image` BLOB in
the table function is likewise a constant (DuckDB table functions take constant
arguments, not row columns) — for per-row images use the `decode_barcode`
scalar in a `SELECT` over your table.

## Examples

```sql
-- Round-trip: text -> QR PNG -> text.
SELECT decode_barcode(generate_qr('https://example.com')) AS back;

-- Read the payload + symbology of a scanned image stored in a table:
SELECT id, decode_barcode(img) AS payload, barcode_format(img) AS symbology
FROM scanned_images;

-- Every code in one image (e.g. a shelf photo with several barcodes):
SELECT seq, format, text FROM decode_barcodes(scan_blob);

-- Generate a store label:
COPY (SELECT generate_barcode('5901234123457', 'EAN_13') AS png)
     TO 'label.png' (FORMAT BINARY);

-- Discover supported symbologies:
SELECT * FROM barcode_formats();
```

## Build

```
make            # configures + builds the release library with metadata footer
make test       # builds, stamps, and runs the SQL-level integration suite
```

`make test` runs `tests/integration.rs` — 10 SQL tests that LOAD the built
`.duckdb_extension` into a real (bundled) in-memory DuckDB and assert the
encode→decode roundtrips (QR, EAN-13, Code-128, sized QR), the format table,
NULL/garbage handling, and the error paths (unknown format, oversize).

## CI

`.github/workflows/ci.yml` / `release.yml` use `extension-ci-tools` (git
submodule) to build and sign for `linux_amd64`, `linux_arm64`, `osx_arm64`, and
`windows_amd64`.

## Notes & limits

- Decoded images: ≤ 20 000 px per side and ≤ 100 M pixels total, else rejected
  before decoding (hostile "image bomb" protection).
- Generated images: `size_px` in `1..=4096`, else a SQL error.
- `NULL` text → `NULL` output; an encode failure (bad payload for the symbology,
  unknown format, oversize) is a clean SQL error that aborts the query.
- `panic = "unwind"`: a Rust panic becomes a DuckDB error, never a host abort.

## License

MIT (extension); engine code adapted from Query-farm `vgi-barcode` (MIT) on
top of `rxing` (Apache-2.0) and `image` (MIT/Apache-2.0).
