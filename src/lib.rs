// DuckDB loadable extension: barcode / QR-code decode and generation, written
// in SQL.
//
// A thin quack-rs binding layer over `barcoding.rs` — a port of the Query-farm
// `vgi-barcode` core that needs no Arrow and no VGI. All the real work (decode
// via the `rxing` ZXing port, encode via `rxing`'s MultiFormatWriter,
// PNG encode/decode via the `image` crate, and the image-bomb dimension guards)
// lives in `barcoding.rs`. This file only moves bytes in and out of DuckDB
// vectors and maps the engine's `Result`/`Option` onto DuckDB's NULL-vs-error
// contract.
//
// # NULL-vs-error contract (mirrors the source worker)
// - `decode_barcode` / `barcode_format` (BLOB -> VARCHAR): NULL in -> NULL out;
//   an undecodable blob OR a valid image with no barcode -> NULL (never an error,
//   never a panic — untrusted bytes must not crash the host).
// - `generate_qr` / `generate_barcode` (text/format/size -> BLOB): NULL text ->
//   NULL out; an encode failure (bad payload, unknown format, bad size) is a
//   clean SQL error that aborts the query.
// - `decode_barcodes(blob)` table: NULL/missing/undecodable blob -> zero rows.
//
// # Hard limits (engine-enforced)
// - Decoded images: <= 20000px per side, <= 1e8 pixels total (rejected at the
//   header stage before pixels are allocated).
// - Generated images: `size_px` in 1..=4096, else a SQL error.
// - `panic = "unwind"` in [profile.release]: quack-rs wraps every callback in
//   catch_unwind so a panic becomes a DuckDB error, not a host abort.

use libduckdb_sys::{
    duckdb_bind_get_parameter, duckdb_bind_get_parameter_count, duckdb_get_blob,
    duckdb_is_null_value, duckdb_vector_size,
};
use quack_rs::connection::{Connection, Registrar};
use quack_rs::error::ExtensionError;
use quack_rs::scalar::{
    ScalarFunctionBuilder, ScalarFunctionInfo, ScalarFunctionSetBuilder, ScalarOverloadBuilder,
};
use quack_rs::table::{BindInfo, FfiBindData, FfiInitData, InitInfo, TableFunctionBuilder};
use quack_rs::types::TypeId;
use quack_rs::vector::{VectorReader, VectorWriter};

mod barcoding;

use barcoding as bc;

// ─────────────────────────────────────────────────────────────────────────────
// Decoders: BLOB -> VARCHAR (any decode failure / no barcode -> NULL)
// ─────────────────────────────────────────────────────────────────────────────

quack_rs::scalar_callback!(decode_barcode_fn, |_info, input, output| {
    unsafe {
        let bytes = VectorReader::new(input, 0);
        let row_count = bytes.row_count();
        let mut writer = VectorWriter::new(output);
        for row in 0..row_count {
            if !bytes.is_valid(row) {
                writer.set_null(row);
                continue;
            }
            match bc::decode_first(bytes.read_blob(row)) {
                Ok(Some(d)) => writer.write_varchar(row, &d.text),
                // No barcode found OR the blob is not a decodable image -> NULL.
                Ok(None) | Err(_) => writer.set_null(row),
            }
        }
    }
});

quack_rs::scalar_callback!(barcode_format_fn, |_info, input, output| {
    unsafe {
        let bytes = VectorReader::new(input, 0);
        let row_count = bytes.row_count();
        let mut writer = VectorWriter::new(output);
        for row in 0..row_count {
            if !bytes.is_valid(row) {
                writer.set_null(row);
                continue;
            }
            match bc::decode_first(bytes.read_blob(row)) {
                Ok(Some(d)) => writer.write_varchar(row, &d.format),
                Ok(None) | Err(_) => writer.set_null(row),
            }
        }
    }
});

// ─────────────────────────────────────────────────────────────────────────────
// Encoders: text[, format[, size]] -> BLOB (PNG). NULL text -> NULL; encode
// failure -> SQL error.
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve the optional `size_px` column value: absent/NULL -> the default; a
/// present-but-out-of-range value is a hard error.
fn resolve_size(
    input: libduckdb_sys::duckdb_data_chunk,
    col: Option<usize>,
    row: usize,
) -> Result<u32, String> {
    unsafe {
        match col {
            None => Ok(bc::DEFAULT_GENERATE_PX),
            Some(c) => {
                let r = VectorReader::new(input, c);
                if !r.is_valid(row) {
                    return Ok(bc::DEFAULT_GENERATE_PX);
                }
                let px = r.read_i64(row);
                bc::check_size(px).map_err(|e| e.0)
            }
        }
    }
}

fn encode_row(
    info: libduckdb_sys::duckdb_function_info,
    input: libduckdb_sys::duckdb_data_chunk,
    output: libduckdb_sys::duckdb_vector,
    row: usize,
    fmt_col: Option<usize>,
    size_col: Option<usize>,
) {
    unsafe {
        let fn_info = ScalarFunctionInfo::new(info);
        let mut writer = VectorWriter::new(output);
        let text = VectorReader::new(input, 0);
        if !text.is_valid(row) {
            writer.set_null(row);
            return;
        }
        let s = text.read_str(row);
        // format (optional col): absent -> QR_CODE; present+bad -> error.
        let format = match fmt_col {
            None => rxing::BarcodeFormat::QR_CODE,
            Some(c) => {
                let f = VectorReader::new(input, c);
                let fs = if f.is_valid(row) {
                    f.read_str(row).to_string()
                } else {
                    String::new()
                };
                match bc::parse_format(&fs) {
                    Ok(f) => f,
                    Err(e) => {
                        fn_info.set_error(&e.0);
                        return;
                    }
                }
            }
        };
        // size (optional col): absent/NULL -> default; out of range -> error.
        let size = match resolve_size(input, size_col, row) {
            Ok(px) => px,
            Err(e) => {
                fn_info.set_error(&e);
                return;
            }
        };
        match match format {
            rxing::BarcodeFormat::QR_CODE => bc::generate_qr(s, size),
            _ => bc::generate_barcode(s, format, size),
        } {
            Ok(png) => writer.write_blob(row, &png),
            Err(e) => {
                fn_info.set_error(&e.0);
            }
        }
    }
}

// generate_qr(text) / generate_qr(text, size_px)
quack_rs::scalar_callback!(generate_qr_1_fn, |info, input, output| {
    unsafe {
        let n = VectorReader::new(input, 0).row_count();
        for row in 0..n {
            encode_row(info, input, output, row, None, None);
        }
    }
});

quack_rs::scalar_callback!(generate_qr_2_fn, |info, input, output| {
    unsafe {
        let n = VectorReader::new(input, 0).row_count();
        for row in 0..n {
            encode_row(info, input, output, row, None, Some(1));
        }
    }
});

// generate_barcode(text, format) / generate_barcode(text, format, size_px)
quack_rs::scalar_callback!(generate_barcode_2_fn, |info, input, output| {
    unsafe {
        let n = VectorReader::new(input, 0).row_count();
        for row in 0..n {
            encode_row(info, input, output, row, Some(1), None);
        }
    }
});

quack_rs::scalar_callback!(generate_barcode_3_fn, |info, input, output| {
    unsafe {
        let n = VectorReader::new(input, 0).row_count();
        for row in 0..n {
            encode_row(info, input, output, row, Some(1), Some(2));
        }
    }
});

// ─────────────────────────────────────────────────────────────────────────────
// Table: barcode_formats()  (static, no args)
// ─────────────────────────────────────────────────────────────────────────────

struct FormatsState {
    next: usize,
    total: usize,
}

quack_rs::table_bind_callback!(bind_barcode_formats, |info| {
    unsafe {
        BindInfo::new(info)
            .add_result_column("format", TypeId::Varchar)
            .set_cardinality(bc::supported_formats().len() as u64, true);
    }
});

quack_rs::table_init_callback!(init_barcode_formats, |info| {
    unsafe {
        let total = bc::supported_formats().len();
        InitInfo::new(info).set_max_threads(1);
        FfiInitData::<FormatsState>::set(info, FormatsState { next: 0, total });
    }
});

quack_rs::table_scan_callback!(scan_barcode_formats, |info, output| {
    unsafe {
        let chunk = quack_rs::data_chunk::DataChunk::from_raw(output);
        let Some(state) = FfiInitData::<FormatsState>::get_mut(info) else {
            chunk.set_size(0);
            return;
        };
        let formats = bc::supported_formats();
        if state.next >= state.total {
            chunk.set_size(0);
            return;
        }
        let batch = (state.total - state.next).min(duckdb_vector_size() as usize);
        let mut col = chunk.writer(0);
        for i in 0..batch {
            col.write_varchar(i, formats[state.next + i]);
        }
        chunk.set_size(batch);
        state.next += batch;
    }
});

// ─────────────────────────────────────────────────────────────────────────────
// Table: decode_barcodes(image BLOB)  (bind-time constant BLOB arg)
// ─────────────────────────────────────────────────────────────────────────────

struct DecodeAllState {
    next: usize,
    total: usize,
    rows: Vec<(String, String)>, // (format, text)
}

quack_rs::table_bind_callback!(bind_decode_barcodes, |info| {
    unsafe {
        let bind_info = BindInfo::new(info);
        bind_info
            .add_result_column("seq", TypeId::BigInt)
            .add_result_column("format", TypeId::Varchar)
            .add_result_column("text", TypeId::Varchar);

        // Read the single positional constant BLOB argument. A NULL/absent arg
        // means "zero rows"; an undecodable blob is handled in init (zero rows,
        // not an error).
        let bytes: Vec<u8> = if duckdb_bind_get_parameter_count(info) > 0 {
            let v = duckdb_bind_get_parameter(info, 0);
            // A NULL bind constant would make duckdb_get_blob read a null StringValue
            // (a host crash); check it first. NULL / empty -> zero rows.
            if duckdb_is_null_value(v) {
                Vec::new()
            } else {
                let b = duckdb_get_blob(v);
                if b.data.is_null() || b.size <= 0 {
                    Vec::new()
                } else {
                    let slice =
                        std::slice::from_raw_parts(b.data as *const u8, b.size as usize);
                    slice.to_vec()
                }
            }
        } else {
            Vec::new()
        };
        FfiBindData::<Vec<u8>>::set(info, bytes);
    }
});

quack_rs::table_init_callback!(init_decode_barcodes, |info| {
    unsafe {
        let rows: Vec<(String, String)> = FfiBindData::<Vec<u8>>::get_from_init(info)
            .map(|bytes| {
                bc::decode_all(&bytes)
                    .map(|results| {
                        results
                            .iter()
                            .map(|d| (d.format.clone(), d.text.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let total = rows.len();
        InitInfo::new(info).set_max_threads(1);
        FfiInitData::<DecodeAllState>::set(info, DecodeAllState { next: 0, total, rows });
    }
});

quack_rs::table_scan_callback!(scan_decode_barcodes, |info, output| {
    unsafe {
        let chunk = quack_rs::data_chunk::DataChunk::from_raw(output);
        let Some(state) = FfiInitData::<DecodeAllState>::get_mut(info) else {
            chunk.set_size(0);
            return;
        };
        if state.next >= state.total {
            chunk.set_size(0);
            return;
        }
        let batch = (state.total - state.next).min(duckdb_vector_size() as usize);
        let (mut seq, mut fmt, mut txt) = (
            chunk.writer(0),
            chunk.writer(1),
            chunk.writer(2),
        );
        for i in 0..batch {
            let (f, t) = &state.rows[state.next + i];
            seq.write_i64(i, (state.next + i) as i64);
            fmt.write_varchar(i, f);
            txt.write_varchar(i, t);
        }
        chunk.set_size(batch);
        state.next += batch;
    }
});

// ─────────────────────────────────────────────────────────────────────────────
// Registration
// ─────────────────────────────────────────────────────────────────────────────

unsafe fn register_all(con: &Connection) -> Result<(), ExtensionError> {
    con.register_scalar(
        ScalarFunctionBuilder::new("decode_barcode")
            .param(TypeId::Blob)
            .returns(TypeId::Varchar)
            .function(decode_barcode_fn),
    )?;

    con.register_scalar(
        ScalarFunctionBuilder::new("barcode_format")
            .param(TypeId::Blob)
            .returns(TypeId::Varchar)
            .function(barcode_format_fn),
    )?;

    // generate_qr(text) / generate_qr(text, size_px)
    con.register_scalar_set(
        ScalarFunctionSetBuilder::new("generate_qr")
            .overload(
                ScalarOverloadBuilder::new()
                    .param(TypeId::Varchar)
                    .returns(TypeId::Blob)
                    .function(generate_qr_1_fn),
            )
            .overload(
                ScalarOverloadBuilder::new()
                    .param(TypeId::Varchar)
                    .param(TypeId::BigInt)
                    .returns(TypeId::Blob)
                    .function(generate_qr_2_fn),
            ),
    )?;

    // generate_barcode(text, format) / generate_barcode(text, format, size_px)
    con.register_scalar_set(
        ScalarFunctionSetBuilder::new("generate_barcode")
            .overload(
                ScalarOverloadBuilder::new()
                    .param(TypeId::Varchar)
                    .param(TypeId::Varchar)
                    .returns(TypeId::Blob)
                    .function(generate_barcode_2_fn),
            )
            .overload(
                ScalarOverloadBuilder::new()
                    .param(TypeId::Varchar)
                    .param(TypeId::Varchar)
                    .param(TypeId::BigInt)
                    .returns(TypeId::Blob)
                    .function(generate_barcode_3_fn),
            ),
    )?;

    con.register_table(
        TableFunctionBuilder::new("barcode_formats")
            .bind(bind_barcode_formats)
            .init(init_barcode_formats)
            .scan(scan_barcode_formats),
    )?;

    con.register_table(
        TableFunctionBuilder::new("decode_barcodes")
            .param(TypeId::Blob)
            .bind(bind_decode_barcodes)
            .init(init_decode_barcodes)
            .scan(scan_decode_barcodes),
    )?;

    Ok(())
}

quack_rs::entry_point_v2!(barcode_init_c_api, |con| register_all(con));
