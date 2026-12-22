use super::*;
use apache_avro::{Decimal, Reader, Writer, types::Value};
use serde::Deserialize;
use std::{fs, path::PathBuf, process};

const SCHEMA: &str = r#"{
  "type": "record",
  "name": "Row",
  "namespace": "test.v1",
  "fields": [
    {"name": "long", "type": "long"},
    {"name": "int", "type": "int"},
    {"name": "flag", "type": "boolean"},
    {"name": "ratio", "type": "float"},
    {"name": "price", "type": "double"},
    {"name": "name", "type": "string"},
    {"name": "blob", "type": "bytes"},
    {"name": "hash", "type": {"type": "fixed", "name": "Hash4", "size": 4}},
    {"name": "otherHash", "type": "Hash4"},
    {"name": "side", "type": {"type": "enum", "name": "Side", "symbols": ["Reserved0", "Buy", "Sell"]}},
    {"name": "amount", "type": {"type": "bytes", "logicalType": "decimal", "precision": 78, "scale": 0}},
    {"name": "maybe", "type": ["null", "long"], "default": null},
    {"name": "maybeSide", "type": ["null", "Side"], "default": null},
    {"name": "skipped", "type": {"type": "map", "values": {"type": "array", "items": "string"}}},
    {"name": "payload", "type": [
      {"type": "record", "name": "Snapshot", "fields": [
        {"name": "levels", "type": {"type": "array", "items": {
          "type": "record", "name": "Level", "fields": [
            {"name": "price", "type": "double"},
            {"name": "size", "type": "double"}
          ]}}}
      ]},
      {"type": "record", "name": "Trade", "fields": [
        {"name": "side", "type": "Side"},
        {"name": "size", "type": "double"}
      ]},
      "null"
    ]}
  ]
}"#;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Row {
    long: i64,
    int: i32,
    flag: bool,
    ratio: f32,
    price: f64,
    name: String,
    blob: Bytes,
    hash: Bytes,
    other_hash: Bytes,
    side: Side,
    amount: Bytes,
    maybe: Option<i64>,
    maybe_side: Option<Side>,
    payload: Payload,
    /// Not in the writer schema: rows written before a field existed.
    added_later: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Bytes(Vec<u8>);

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BytesVisitor;
        impl Visitor<'_> for BytesVisitor {
            type Value = Bytes;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("bytes")
            }
            fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Bytes, E> {
                Ok(Bytes(bytes.to_vec()))
            }
        }
        deserializer.deserialize_bytes(BytesVisitor)
    }
}

#[derive(Debug, Deserialize, PartialEq)]
enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Deserialize, PartialEq)]
enum Payload {
    Snapshot { levels: Vec<Level> },
    Trade { side: Side, size: f64 },
    Nothing,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Level {
    price: f64,
    size: f64,
}

fn temp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avro_decode_{name}_{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("rows.avro")
}

fn row(index: i64) -> Value {
    let side = |index: i64| {
        Value::Enum(
            1 + (index % 2) as u32,
            ["Buy", "Sell"][(index % 2) as usize].into(),
        )
    };
    let payload = match index % 3 {
        0 => Value::Union(
            0,
            Box::new(Value::Record(vec![(
                "levels".into(),
                Value::Array(
                    (0..index % 7)
                        .map(|level| {
                            Value::Record(vec![
                                ("price".into(), Value::Double(100.0 + level as f64)),
                                ("size".into(), Value::Double(level as f64 / 4.0)),
                            ])
                        })
                        .collect(),
                ),
            )])),
        ),
        1 => Value::Union(
            1,
            Box::new(Value::Record(vec![
                ("side".into(), side(index)),
                ("size".into(), Value::Double(index as f64 * 0.5)),
            ])),
        ),
        _ => Value::Union(2, Box::new(Value::Null)),
    };
    Value::Record(vec![
        ("long".into(), Value::Long(-index * 1_000_000_007)),
        ("int".into(), Value::Int(index as i32 - 50)),
        ("flag".into(), Value::Boolean(index % 2 == 0)),
        ("ratio".into(), Value::Float(index as f32 / 3.0)),
        ("price".into(), Value::Double(index as f64 * 1.25)),
        ("name".into(), Value::String(format!("row {index}"))),
        (
            "blob".into(),
            Value::Bytes(vec![index as u8; (index % 5) as usize]),
        ),
        ("hash".into(), Value::Fixed(4, vec![index as u8, 1, 2, 3])),
        (
            "otherHash".into(),
            Value::Fixed(4, vec![3, 2, 1, index as u8]),
        ),
        ("side".into(), side(index)),
        (
            "amount".into(),
            Value::Decimal(Decimal::from(
                num_bigint::BigInt::from(index - 10).to_signed_bytes_be(),
            )),
        ),
        (
            "maybe".into(),
            if index % 2 == 0 {
                Value::Union(0, Box::new(Value::Null))
            } else {
                Value::Union(1, Box::new(Value::Long(index)))
            },
        ),
        (
            "maybeSide".into(),
            if index % 4 == 0 {
                Value::Union(0, Box::new(Value::Null))
            } else {
                Value::Union(1, Box::new(side(index)))
            },
        ),
        (
            "skipped".into(),
            Value::Map(
                (0..index % 3)
                    .map(|key| {
                        (
                            format!("k{key}"),
                            Value::Array(vec![Value::String("x".into()); key as usize]),
                        )
                    })
                    .collect(),
            ),
        ),
        ("payload".into(), payload),
    ])
}

fn write_rows(path: &Path, codec: Codec, rows: impl IntoIterator<Item = Value>) {
    let schema = Schema::parse_str(SCHEMA).unwrap();
    let mut writer = Writer::builder()
        .writer(Vec::new())
        .schema(&schema)
        .codec(codec)
        // Small blocks, so a file spans many.
        .block_size(256)
        .build();
    for row in rows {
        writer.append(row).unwrap();
    }
    fs::write(path, writer.into_inner().unwrap()).unwrap();
}

/// What `apache_avro::Reader` and `from_value` make of the same file.
fn read_generic<T: DeserializeOwned>(path: &Path) -> Vec<T> {
    Reader::new(fs::File::open(path).unwrap())
        .unwrap()
        .map(|value| apache_avro::from_value(&value.unwrap()).unwrap())
        .collect()
}

#[test]
fn every_codec_decodes_rows_as_from_value_does() {
    for codec in [
        Codec::Null,
        Codec::Deflate,
        Codec::Zstandard(Default::default()),
    ] {
        let path = temp_path(&format!("codec_{}", <&str>::from(codec)));
        write_rows(&path, codec, (0..200).map(row));
        let rows: Vec<Row> = read_all(&path).unwrap();
        assert_eq!(rows.len(), 200);
        assert_eq!(rows, read_generic::<Row>(&path), "{codec:?}");
        assert_eq!(rows[3].maybe, Some(3));
        assert_eq!(rows[4].maybe_side, None);
        assert_eq!(rows[5].maybe_side, Some(Side::Sell));
        assert_eq!(
            rows[6].payload,
            Payload::Snapshot {
                levels: (0..6)
                    .map(|level| Level {
                        price: 100.0 + level as f64,
                        size: level as f64 / 4.0,
                    })
                    .collect(),
            }
        );
        assert_eq!(
            rows[7].payload,
            Payload::Trade {
                side: Side::Sell,
                size: 3.5,
            }
        );
        assert_eq!(rows[8].payload, Payload::Nothing);
        assert_eq!(rows[0].added_later, None);
    }
}

#[test]
fn a_row_type_reads_only_the_fields_it_names() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Narrow {
        name: String,
        side: Side,
    }
    let path = temp_path("narrow");
    write_rows(&path, Codec::Null, (0..20).map(row));
    let rows: Vec<Narrow> = read_all(&path).unwrap();
    assert_eq!(rows, read_generic::<Narrow>(&path));
    assert_eq!(
        rows[9],
        Narrow {
            name: "row 9".into(),
            side: Side::Sell,
        }
    );
}

#[test]
fn an_empty_file_has_no_rows() {
    let path = temp_path("empty");
    write_rows(&path, Codec::Null, []);
    assert_eq!(read_all::<Row>(&path).unwrap(), Vec::new());
}

#[test]
fn a_truncated_file_is_an_error() {
    let path = temp_path("truncated");
    write_rows(&path, Codec::Null, (0..50).map(row));
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();
    assert!(read_all::<Row>(&path).is_err());
}

#[test]
fn an_enum_symbol_the_row_type_lacks_is_an_error() {
    let path = temp_path("reserved");
    let mut reserved = row(1);
    let Value::Record(fields) = &mut reserved else {
        unreachable!()
    };
    fields[9].1 = Value::Enum(0, "Reserved0".into());
    write_rows(&path, Codec::Null, [reserved]);
    let error = read_all::<Row>(&path).unwrap_err();
    assert!(format!("{error:#}").contains("Reserved0"), "{error:#}");
}

/// Writers may split an array into several blocks, and give a block a
/// negative count followed by its byte size.
#[test]
fn arrays_split_into_blocks_decode_whole() {
    let schema = Schema::parse_str(r#"{"type": "array", "items": "long"}"#).unwrap();
    let mut compiler = Compiler::new(&schema).unwrap();
    let root = compiler.compile(&schema, &None).unwrap();
    // Two items, then three items with a byte size (zigzag: -3 is 5), then end.
    let datum = [4, 2, 4, 5, 6, 6, 8, 10, 0];
    let mut input = datum.as_slice();
    let items: Vec<i64> = Vec::deserialize(Decoder {
        plan: &compiler.plan,
        node: root,
        input: &mut input,
    })
    .unwrap();
    assert_eq!(items, vec![1, 2, 3, 4, 5]);
    assert!(input.is_empty());
}

#[test]
fn ignored_arrays_with_negative_block_counts_skip_by_byte_size() {
    let schema = Schema::parse_str(r#"{"type": "array", "items": "long"}"#).unwrap();
    let mut compiler = Compiler::new(&schema).unwrap();
    let root = compiler.compile(&schema, &None).unwrap();
    // Two items, then a block of two items with byte size 1 (zigzag: -2 is 3,
    // 1 is 2), then end. The sized block holds one byte, 0x80, which is not two
    // longs: read item by item it runs into the end marker and past the input,
    // so only skipping the block by its byte size gets through.
    let datum = [4, 2, 4, 3, 2, 0x80, 0];
    let mut input = datum.as_slice();
    let _: de::IgnoredAny = de::IgnoredAny::deserialize(Decoder {
        plan: &compiler.plan,
        node: root,
        input: &mut input,
    })
    .unwrap();
    assert!(input.is_empty());
}

/// Collect the records a reader keeps for `[start, end)`, the way every
/// exchange reader filters: on the record's own timestamp, in file order.
fn read_range(path: &Path, start: i64, end: i64) -> Vec<i64> {
    let mut kept = Vec::new();
    read_rows(path, |time: i64| {
        if time >= start && time < end {
            kept.push(time);
        }
        Ok(())
    })
    .unwrap();
    kept
}

#[test]
fn windowing_an_unsorted_archive_keeps_every_record_the_full_range_keeps() {
    let path = temp_path("unsorted");
    let schema = Schema::Long;
    let mut writer = Writer::with_codec(&schema, Vec::new(), Codec::Deflate);
    // Live recordings key records on exchange event time, so a later record can
    // carry an earlier timestamp. 10 trails 11 and 12 here.
    for value in [1, 11, 12, 10, 15, 17] {
        writer.append(Value::Long(value)).unwrap();
        writer.flush().unwrap(); // Separate compressed blocks exercise block boundaries.
    }
    fs::write(&path, writer.into_inner().unwrap()).unwrap();

    let whole = read_range(&path, 0, 16);
    assert_eq!(whole, [1, 11, 12, 10, 15]);
    // No chunk boundary may drop, duplicate, or reject the out-of-order record.
    for chunk in [1, 2, 3, 4, 5, 8, 16] {
        let mut windowed = Vec::new();
        let mut start = 0;
        while start < 16 {
            let end = (start + chunk).min(16);
            windowed.extend(read_range(&path, start, end));
            start = end;
        }
        windowed.sort_unstable();
        let mut expected = whole.clone();
        expected.sort_unstable();
        assert_eq!(windowed, expected, "chunk {chunk}");
    }
}

#[test]
fn reading_while_stops_at_the_first_refused_row() {
    let path = temp_path("while");
    write_rows(&path, Codec::Null, (0..50).map(row));
    let mut seen = Vec::new();
    read_rows_while(&path, |row: Row| {
        seen.push(row.int);
        Ok(row.int < -45)
    })
    .unwrap();
    assert_eq!(seen, [-50, -49, -48, -47, -46, -45]);
}

/// The inline fast paths must give exactly what the `BigInt` and `hex_data`
/// routes give, or replayed prices and ids would drift.
#[test]
fn decimals_and_hex_convert_as_the_general_routes_do() {
    use monte_venues::evm::hex::hex_data;
    let values: Vec<BigInt> = [
        0i128,
        1,
        -1,
        127,
        128,
        -128,
        -129,
        255,
        256,
        21_063_000_000_000_000,
        i64::MAX as i128,
        i64::MIN as i128,
        i64::MAX as i128 + 1,
        i64::MIN as i128 - 1,
        24_976_270_219_000_000_000_000,
        -24_976_270_219_000_000_000_000,
        i128::MAX,
    ]
    .into_iter()
    .map(BigInt::from)
    .chain([BigInt::from(10).pow(77), -BigInt::from(10).pow(77)])
    .collect();
    for value in values {
        let decimal = UnscaledDecimal::from(value.clone());
        assert_eq!(decimal.value(), value);
        assert_eq!(decimal.to_decimal_string(), value.to_str_radix(10));
        for scale in [0, 6, 18] {
            assert_eq!(
                decimal.scaled(scale).unwrap().to_bits(),
                crate::replay::scaled_decimal_to_f64(&value, scale)
                    .unwrap()
                    .to_bits(),
                "{value} at scale {scale}"
            );
        }
    }
    for len in [0, 1, 20, 32, 40, 41, 64] {
        let bytes: Vec<u8> = (0..len).map(|byte| (byte * 37 + 11) as u8).collect();
        let hex = Hex(RawBytes::new(&bytes));
        assert_eq!(hex.to_hex(), hex_data(&bytes));
        assert_eq!(hex.0.as_slice(), bytes.as_slice());
    }
}

#[test]
fn read_header_metadata_reads_key_and_rejects_incomplete_headers() {
    let schema = Schema::Long;

    // Valid Avro file with custom metadata key.
    let with_meta = temp_path("header_meta_present");
    let mut writer = Writer::with_codec(&schema, Vec::new(), Codec::Null);
    writer
        .add_user_metadata("market_definition".to_owned(), r#"{"instrument":"TEST"}"#)
        .unwrap();
    writer.append(Value::Long(1)).unwrap();
    let full_bytes = writer.into_inner().unwrap();
    fs::write(&with_meta, &full_bytes).unwrap();
    assert_eq!(
        read_header_metadata(&with_meta, "market_definition").unwrap(),
        Some(br#"{"instrument":"TEST"}"#.to_vec())
    );
    assert_eq!(read_header_metadata(&with_meta, "other_key").unwrap(), None);

    // Valid Avro file without custom metadata.
    let without_meta = temp_path("header_meta_absent");
    write_rows(&without_meta, Codec::Null, [row(1)]);
    assert_eq!(
        read_header_metadata(&without_meta, "market_definition").unwrap(),
        None
    );

    // Empty file (e.g. open recorder segment).
    let empty = temp_path("header_meta_empty");
    fs::write(&empty, []).unwrap();
    assert!(read_header_metadata(&empty, "market_definition").is_err());

    // Bad magic bytes.
    let bad_magic = temp_path("header_meta_bad_magic");
    fs::write(&bad_magic, b"not an avro file at all").unwrap();
    assert!(read_header_metadata(&bad_magic, "market_definition").is_err());

    // Truncated header (mid-map and missing last byte of sync marker).
    let truncated = temp_path("header_meta_truncated");
    fs::write(&truncated, &full_bytes[..20]).unwrap();
    assert!(read_header_metadata(&truncated, "market_definition").is_err());

    let mut header_only_writer = Writer::with_codec(&schema, Vec::new(), Codec::Null);
    header_only_writer
        .add_user_metadata("market_definition".to_owned(), r#"{"instrument":"TEST"}"#)
        .unwrap();
    let header_only = header_only_writer.into_inner().unwrap();
    let truncated_sync = temp_path("header_meta_truncated_sync");
    fs::write(&truncated_sync, &header_only[..header_only.len() - 1]).unwrap();
    assert!(read_header_metadata(&truncated_sync, "market_definition").is_err());

    // Corrupt varint declaring i64::MAX key length (must return Err, not OOM).
    // Zigzag(i64::MAX) = u64::MAX - 1 = 0xff..fe -> varint [0xfe, 0xff x 8, 0x01].
    let huge_varint: [u8; 10] = [0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
    let corrupt_key_len = temp_path("header_meta_corrupt_key_len");
    let mut bytes = Vec::from(*b"Obj\x01");
    bytes.push(0x02); // zigzag(1) = 2 (1 map entry)
    bytes.extend_from_slice(&huge_varint);
    fs::write(&corrupt_key_len, &bytes).unwrap();
    assert!(read_header_metadata(&corrupt_key_len, "market_definition").is_err());

    // Corrupt varint declaring i64::MAX value length for matching key (must return Err, not OOM).
    let corrupt_val_len = temp_path("header_meta_corrupt_val_len");
    let mut bytes = Vec::from(*b"Obj\x01");
    bytes.push(0x02); // 1 map entry
    let key = b"market_definition";
    bytes.push((key.len() << 1) as u8);
    bytes.extend_from_slice(key);
    bytes.extend_from_slice(&huge_varint);
    fs::write(&corrupt_val_len, &bytes).unwrap();
    assert!(read_header_metadata(&corrupt_val_len, "market_definition").is_err());
}

#[test]
fn decompress_zstd_block_handles_edge_cases() {
    let mut out = Vec::new();

    // Empty input clears `out` and succeeds.
    out.extend_from_slice(b"stale");
    decompress_zstd_block(&[], &mut out).unwrap();
    assert!(out.is_empty());

    // Multi-frame (concatenated) zstd block.
    let part1 = b"first zstd frame payload";
    let part2 = b" - second zstd frame payload";
    let mut multi_frame = zstd::bulk::compress(part1, 1).unwrap();
    multi_frame.extend_from_slice(&zstd::bulk::compress(part2, 1).unwrap());
    decompress_zstd_block(&multi_frame, &mut out).unwrap();
    let mut expected_multi = Vec::new();
    expected_multi.extend_from_slice(part1);
    expected_multi.extend_from_slice(part2);
    assert_eq!(out, expected_multi);

    // Output larger than the 64 KiB reserve step spans multiple loop iterations.
    let large_plain: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
    let large_compressed = zstd::bulk::compress(&large_plain, 1).unwrap();
    decompress_zstd_block(&large_compressed, &mut out).unwrap();
    assert_eq!(out, large_plain);

    // Truncated zstd frame returns an error.
    let valid_compressed = zstd::bulk::compress(b"hello world zstd recovery", 1).unwrap();
    let truncated = &valid_compressed[..valid_compressed.len() - 1];
    assert!(decompress_zstd_block(truncated, &mut out).is_err());

    // Corrupt frame returns an error, and the thread-local decoder recovers cleanly
    // for a subsequent valid block on the same thread.
    assert!(decompress_zstd_block(b"not a valid zstd frame", &mut out).is_err());
    decompress_zstd_block(&valid_compressed, &mut out).unwrap();
    assert_eq!(out, b"hello world zstd recovery");
}

#[test]
fn decimal_storage_preserves_the_sign_across_the_inline_boundary() {
    for len in [8, 9, 13, 15, 16, 17, 33] {
        for leading in [0x7f, 0x80] {
            let mut bytes = vec![0xab; len];
            bytes[0] = leading;
            let decimal = UnscaledDecimal::from_bytes(&bytes);
            assert_eq!(decimal.value(), BigInt::from_signed_bytes_be(&bytes));
            assert_eq!(decimal.to_decimal_string(), decimal.value().to_string());
        }
    }
}
