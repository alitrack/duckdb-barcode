LOAD '/mnt/d/wsl2/duckdb-barcode/target/release/barcode.duckdb_extension';

.print === functions ===
SELECT count(*) AS n FROM duckdb_functions() WHERE function_name IN
 ('decode_barcode','barcode_format','generate_qr','generate_barcode','decode_barcodes','barcode_formats');

.print === barcode_formats table ===
SELECT count(*) AS n FROM barcode_formats();
SELECT format FROM barcode_formats() ORDER BY format LIMIT 5;

.print === generate QR then decode (roundtrip) ===
SELECT
  decode_barcode(generate_qr('hello duckdb')) AS decoded_text,
  barcode_format(generate_qr('hello duckdb')) AS fmt;

.print === generate with size ===
SELECT octet_length(generate_qr('sized', 512)) AS bytes;

.print === generate EAN-13 then decode ===
SELECT
  decode_barcode(generate_barcode('5901234123457', 'EAN_13')) AS ean_text,
  barcode_format(generate_barcode('5901234123457', 'EAN_13')) AS ean_fmt;

.print === generate CODE_128 ===
SELECT decode_barcode(generate_barcode('ABC-123', 'CODE_128', 400)) AS c128;

.print === decode_barcodes table (all in one image) ===
SELECT seq, format, text FROM decode_barcodes(generate_qr('table test'));

.print === NULL handling ===
SELECT decode_barcode(NULL) IS NULL AS null_in_null_out,
       barcode_format(NULL) IS NULL AS fmt_null;

.print === garbage -> NULL (no error) ===
SELECT decode_barcode(to_blob('not an image')) AS garbage;
