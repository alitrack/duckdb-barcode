//! SQL-level integration tests: LOAD the built `.duckdb_extension` into a real
//! in-memory DuckDB and exercise the whole barcode surface — 2 decoders
//! (BLOB -> VARCHAR), 2 encoders (text/format/size -> BLOB PNG, with overloads),
//! and 2 table functions (`barcode_formats()` static, `decode_barcodes(blob)`
//! bind-time-constant).
//!
//! The encode/decode roundtrip is the core guarantee: `decode_barcode
//! (generate_qr(text)) = text`. BLOBs are produced by the encoders (no fixture
//! files needed); where a raw BLOB literal is required we use the portable
//! `CAST('..' AS BLOB)` (the `x'..'` syntax is not in the bundled v1.1.0).

use quack_rs::testing::InMemoryDb;

fn db() -> InMemoryDb {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/release/barcode.duckdb_extension");
    assert!(path.exists(), "build first: make release -> {path:?}");
    let d = InMemoryDb::open_unsigned().expect("open in-memory db");
    d.execute_batch(&format!("LOAD '{}'", path.display()))
        .expect("load extension");
    d
}

#[test]
fn barcode_formats_table() {
    let d = db();
    let n: i64 = d.query_one("SELECT count(*) FROM barcode_formats()").unwrap();
    assert_eq!(n, 13);
    // Spot-check a few canonical names.
    let has_qr: bool =
        d.query_one::<i64>("SELECT count(*) FROM barcode_formats() WHERE format = 'QR_CODE'")
            .unwrap()
            == 1;
    let has_ean: bool =
        d.query_one::<i64>("SELECT count(*) FROM barcode_formats() WHERE format = 'EAN_13'")
            .unwrap()
            == 1;
    assert!(has_qr && has_ean);
}

#[test]
fn qr_roundtrip_text_and_format() {
    let d = db();
    let text: Option<String> = d
        .query_one("SELECT decode_barcode(generate_qr('hello duckdb'))")
        .unwrap();
    assert_eq!(text.as_deref(), Some("hello duckdb"));
    let fmt: Option<String> = d
        .query_one("SELECT barcode_format(generate_qr('hello duckdb'))")
        .unwrap();
    assert_eq!(fmt.as_deref(), Some("QR_CODE"));
}

#[test]
fn qr_with_size_roundtrips() {
    let d = db();
    let text: Option<String> = d
        .query_one("SELECT decode_barcode(generate_qr('sized payload', 512))")
        .unwrap();
    assert_eq!(text.as_deref(), Some("sized payload"));
}

#[test]
fn ean13_roundtrip() {
    let d = db();
    let text: Option<String> = d
        .query_one("SELECT decode_barcode(generate_barcode('5901234123457', 'EAN_13'))")
        .unwrap();
    assert_eq!(text.as_deref(), Some("5901234123457"));
    let fmt: Option<String> = d
        .query_one("SELECT barcode_format(generate_barcode('5901234123457', 'EAN_13'))")
        .unwrap();
    assert_eq!(fmt.as_deref(), Some("EAN_13"));
}

#[test]
fn code128_roundtrip() {
    let d = db();
    let text: Option<String> = d
        .query_one("SELECT decode_barcode(generate_barcode('ABC-123', 'CODE_128', 400))")
        .unwrap();
    assert_eq!(text.as_deref(), Some("ABC-123"));
}

#[test]
fn decoder_null_and_garbage() {
    let d = db();
    // NULL blob -> NULL out (both decoders).
    let t: Option<String> = d.query_one("SELECT decode_barcode(CAST(NULL AS BLOB))").unwrap();
    assert_eq!(t, None);
    let f: Option<String> = d
        .query_one("SELECT barcode_format(CAST(NULL AS BLOB))")
        .unwrap();
    assert_eq!(f, None);
    // Not-an-image blob -> NULL (never an error, never a crash).
    let g: Option<String> = d
        .query_one("SELECT decode_barcode(CAST('not an image' AS BLOB))")
        .unwrap();
    assert_eq!(g, None);
}

#[test]
fn encoder_null_text_and_errors() {
    let d = db();
    // NULL text -> NULL out.
    let t: Option<Vec<u8>> = d
        .query_one("SELECT generate_qr(CAST(NULL AS VARCHAR))")
        .unwrap();
    assert_eq!(t, None);
    // Unknown format -> clean SQL error (not a NULL, not a crash).
    let bad = d.query_one::<Vec<u8>>(
        "SELECT generate_barcode('123456789012', 'NOT_A_FORMAT')",
    );
    assert!(bad.is_err(), "unknown format must error");
    // Out-of-range size -> clean SQL error.
    let big = d
        .query_one::<Vec<u8>>("SELECT generate_qr('x', 999999)");
    assert!(big.is_err(), "oversized size_px must error");
}

#[test]
fn decode_barcodes_table_roundtrip() {
    let d = db();
    // Every barcode found in a freshly generated QR image.
    let row: (i64, String, String) = d
        .conn()
        .prepare("SELECT seq, format, text FROM decode_barcodes(generate_qr('table test')) ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0).unwrap(), r.get(1).unwrap(), r.get(2).unwrap())))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(row.0, 0);
    assert_eq!(row.1, "QR_CODE");
    assert_eq!(row.2, "table test");
}

#[test]
fn decode_barcodes_table_null_and_garbage_zero_rows() {
    let d = db();
    // NULL bind constant -> zero rows (must not crash the host).
    let n1: i64 = d
        .query_one("SELECT count(*) FROM decode_barcodes(CAST(NULL AS BLOB))")
        .unwrap();
    assert_eq!(n1, 0);
    // Not-an-image bind constant -> zero rows.
    let n2: i64 = d
        .query_one("SELECT count(*) FROM decode_barcodes(CAST('junk bytes' AS BLOB))")
        .unwrap();
    assert_eq!(n2, 0);
}

#[test]
fn multi_format_in_one_call() {
    let d = db();
    // Two different encodings, each decodable, through the same decoder.
    let q: Option<String> = d
        .query_one("SELECT decode_barcode(generate_qr('payload-q'))")
        .unwrap();
    // ITF (Interleaved 2 of 5) is digit-only and round-trips exactly. (Code-39
    // inserts a '+' between characters, so 'payload-c' decodes as
    // '+P+A+Y+L+O+A+D-+C' — faithful to that symbology, not an exact roundtrip.)
    let c: Option<String> = d
        .query_one("SELECT decode_barcode(generate_barcode('012345', 'ITF'))")
        .unwrap();
    assert_eq!(q.as_deref(), Some("payload-q"));
    assert_eq!(c.as_deref(), Some("012345"));
}
