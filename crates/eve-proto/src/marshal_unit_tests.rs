//! Unit and mutation-killing tests for `eve_proto::marshal`.

use super::*;
use crate::{MarshalOpcode, ProtoError, PyRep, MARSHAL_HEADER_BYTE, MARSHAL_STRING_TABLE, SAVE_FLAG};

#[test]
fn integer_real_bytes_string_and_container_boundaries_roundtrip() {
    // Integer opcode boundaries: -1, 0, 1, i8, i16, i32, i64
    let ints = [
        (-1, MarshalOpcode::PyMinusOne as u8),
        (0, MarshalOpcode::PyZeroInteger as u8),
        (1, MarshalOpcode::PyOneInteger as u8),
        (-128, MarshalOpcode::PyByte as u8),
        (-2, MarshalOpcode::PyByte as u8),
        (2, MarshalOpcode::PyByte as u8),
        (127, MarshalOpcode::PyByte as u8),
        (-32_768, MarshalOpcode::PySignedShort as u8),
        (-129, MarshalOpcode::PySignedShort as u8),
        (128, MarshalOpcode::PySignedShort as u8),
        (32_767, MarshalOpcode::PySignedShort as u8),
        (i32::MIN as i64, MarshalOpcode::PyLong as u8),
        (-32_769, MarshalOpcode::PyLong as u8),
        (32_768, MarshalOpcode::PyLong as u8),
        (i32::MAX as i64, MarshalOpcode::PyLong as u8),
        (i32::MIN as i64 - 1, MarshalOpcode::PyLongLong as u8),
        (i32::MAX as i64 + 1, MarshalOpcode::PyLongLong as u8),
        (i64::MIN, MarshalOpcode::PyLongLong as u8),
        (i64::MAX, MarshalOpcode::PyLongLong as u8),
    ];
    for (val, expected_op) in ints {
        let rep = PyRep::Integer(val);
        let enc = encode(&rep);
        assert_eq!(enc[5], expected_op, "unexpected opcode for {val}");
        assert_eq!(decode(&enc).unwrap(), rep);
    }

    // Real 0.0 vs -0.0 vs non-zero
    let pos_zero = encode(&PyRep::Real(0.0));
    assert_eq!(pos_zero[5], MarshalOpcode::PyZeroReal as u8);
    assert_eq!(decode(&pos_zero).unwrap(), PyRep::Real(0.0));

    let neg_zero = encode(&PyRep::Real(-0.0));
    assert_eq!(neg_zero[5], MarshalOpcode::PyReal as u8);
    let dec_neg_zero = decode(&neg_zero).unwrap();
    let PyRep::Real(nz) = dec_neg_zero else {
        panic!("expected Real");
    };
    assert!(nz == 0.0 && nz.is_sign_negative());

    // Bytes boundaries: 0, 1, 2, 255 (PyShortString), 256 (PyLongString)
    for (len, expected_op) in [
        (0usize, MarshalOpcode::PyEmptyString as u8),
        (1, MarshalOpcode::PyCharString as u8),
        (2, MarshalOpcode::PyShortString as u8),
        (254, MarshalOpcode::PyShortString as u8),
        (255, MarshalOpcode::PyShortString as u8),
        (256, MarshalOpcode::PyLongString as u8),
    ] {
        let b = PyRep::Bytes(vec![0x5A; len]);
        let enc = encode(&b);
        assert_eq!(enc[5], expected_op, "unexpected bytes opcode for len {len}");
        assert_eq!(decode(&enc).unwrap(), b);
    }

    // Strings: empty, short, and >= 255 (size_ex 0xFF)
    assert_eq!(
        encode(&PyRep::String(String::new()))[5],
        MarshalOpcode::PyEmptyWString as u8
    );
    let long_str = PyRep::String("A".repeat(300));
    assert_eq!(decode(&encode(&long_str)).unwrap(), long_str);

    // Tuples (0, 1, 2, 3) and Lists (0, 1, 2)
    for n in 0..=3 {
        let t = PyRep::Tuple(vec![PyRep::Integer(1); n]);
        assert_eq!(decode(&encode(&t)).unwrap(), t);
        let l = PyRep::List(vec![PyRep::Integer(2); n]);
        assert_eq!(decode(&encode(&l)).unwrap(), l);
    }

    // Buffer, Picked, SubStruct, ChecksumedStream, SubStream
    let composite = PyRep::Tuple(vec![
        PyRep::Buffer(vec![1, 2, 3]),
        PyRep::Picked(vec![0x80, 0x02, b'.']),
        PyRep::SubStruct(Box::new(PyRep::Bool(false))),
        PyRep::ChecksumedStream {
            checksum: 0xDEAD_BEEF,
            body: Box::new(PyRep::Integer(7)),
        },
        PyRep::SubStream(Box::new(PyRep::Token("sub.Token".into()))),
    ]);
    assert_eq!(decode(&encode(&composite)).unwrap(), composite);
}

#[test]
fn high_level_projections_and_object_variants_roundtrip() {
    // IndexRowset, TupleSet, PySet, Set, util.Row
    let idx_rs = PyRep::index_rowset(
        "itemID",
        vec!["itemID", "typeID"],
        vec![(
            PyRep::Integer(100),
            vec![PyRep::Integer(100), PyRep::Integer(34)],
        )],
    );
    assert_eq!(decode(&encode(&idx_rs)).unwrap(), idx_rs);

    let ts = PyRep::tuple_set(
        vec!["colA", "colB"],
        vec![vec![PyRep::Integer(1), PyRep::String("x".into())]],
    );
    assert_eq!(
        decode(&encode(&ts)).unwrap(),
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::String("colA".into()), PyRep::String("colB".into())]),
            PyRep::List(vec![PyRep::List(vec![
                PyRep::Integer(1),
                PyRep::String("x".into()),
            ])]),
        ])
    );

    let empty_pyset = PyRep::PySet(Vec::new());
    let enc_empty_pyset = encode(&empty_pyset);
    assert_eq!(enc_empty_pyset[5], MarshalOpcode::PyObjectEx1 as u8);
    assert_eq!(decode(&enc_empty_pyset).unwrap(), empty_pyset);

    let pyset = PyRep::PySet(vec![PyRep::Integer(10), PyRep::Integer(20)]);
    let enc_pyset = encode(&pyset);
    assert_eq!(enc_pyset[5], MarshalOpcode::PyObjectEx1 as u8);
    assert_eq!(decode(&enc_pyset).unwrap(), pyset);
    let set_alias = PyRep::Set(vec![PyRep::Integer(10), PyRep::Integer(20)]);
    assert_eq!(encode(&set_alias), enc_pyset);
    assert_eq!(decode(&encode(&set_alias)).unwrap(), pyset);

    let util_row = PyRep::Object {
        type_name: "util.Row".into(),
        args: Box::new(PyRep::Dict(vec![(
            PyRep::String("line".into()),
            PyRep::List(vec![PyRep::Integer(1)]),
        )])),
    };
    let enc_row = encode(&util_row);
    assert_eq!(enc_row[5], MarshalOpcode::PyObjectEx2 as u8);
    assert_eq!(decode(&enc_row).unwrap(), util_row);

    // DBRow with empty columns uses raw_rle directly
    let hdr = crate::DBRowDescriptor::new([("id", crate::DbColumnType::I4)]).to_pyrep();
    let raw_dbrow = PyRep::DBRow {
        header: Box::new(hdr),
        columns: Vec::new(),
        raw_rle: Vec::new(),
    };
    let dec_dbrow = decode(&encode(&raw_dbrow)).unwrap();
    assert_eq!(dec_dbrow.dbrow_get("id"), Some(&PyRep::Integer(0)));
}

#[test]
fn decoder_legacy_opcodes_varint_string_table_ucs2_and_object_fallbacks() {
    // PyVarInteger: 0-byte, positive 2-byte, negative sign-extended 1-byte and 2-byte
    let make_frame = |body: &[u8]| -> Vec<u8> {
        let mut f = vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0];
        f.extend_from_slice(body);
        f
    };

    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyVarInteger as u8, 0])).unwrap(),
        PyRep::Integer(0)
    );
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyVarInteger as u8, 2, 0x39, 0x05])).unwrap(),
        PyRep::Integer(0x0539)
    );
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyVarInteger as u8, 1, 0xFE])).unwrap(),
        PyRep::Integer(-2)
    );
    assert_eq!(
        decode(&make_frame(&[
            MarshalOpcode::PyVarInteger as u8,
            9,
            0x01,
            0,
            0,
            0,
            0,
            0,
            0,
            0x80,
            0x00
        ]))
        .unwrap(),
        PyRep::Integer(0x8000_0000_0000_0001_u64 as i64)
    );
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyVarInteger as u8, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
        Err(ProtoError::UnexpectedEof)
    );

    // PyStringTableItem: 1-based index into MARSHAL_STRING_TABLE
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyStringTableItem as u8, 1])).unwrap(),
        PyRep::String(MARSHAL_STRING_TABLE[0].to_string())
    );
    let last_idx = MARSHAL_STRING_TABLE.len() as u8;
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyStringTableItem as u8, last_idx])).unwrap(),
        PyRep::String(MARSHAL_STRING_TABLE[(last_idx - 1) as usize].to_string())
    );
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyStringTableItem as u8, 0])),
        Err(ProtoError::UnsupportedOpcode(MarshalOpcode::PyStringTableItem as u8))
    );
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyStringTableItem as u8, last_idx + 1])),
        Err(ProtoError::UnsupportedOpcode(MarshalOpcode::PyStringTableItem as u8))
    );

    // PyWStringUCS2Char and PyWStringUCS2
    assert_eq!(
        decode(&make_frame(&[MarshalOpcode::PyWStringUCS2Char as u8, 0xA9, 0x00])).unwrap(),
        PyRep::String("©".into())
    );
    assert_eq!(
        decode(&make_frame(&[
            MarshalOpcode::PyWStringUCS2 as u8,
            2,
            b'O',
            0,
            b'K',
            0
        ]))
        .unwrap(),
        PyRep::String("OK".into())
    );

    // PyObject fallback branches when args do not match KeyVal / Rowset / IndexRowset / set shape
    let kv_non_dict = PyRep::Object {
        type_name: "util.KeyVal".into(),
        args: Box::new(PyRep::Integer(1)),
    };
    assert_eq!(decode(&encode(&kv_non_dict)).unwrap(), kv_non_dict);

    let rs_bad_lines = PyRep::Object {
        type_name: "util.Rowset".into(),
        args: Box::new(PyRep::Dict(vec![
            (
                PyRep::String("header".into()),
                PyRep::List(vec![PyRep::String("a".into())]),
            ),
            (
                PyRep::String("lines".into()),
                PyRep::List(vec![PyRep::Integer(1)]),
            ),
        ])),
    };
    assert_eq!(decode(&encode(&rs_bad_lines)).unwrap(), rs_bad_lines);

    let irs_bad_items = PyRep::Object {
        type_name: "util.IndexRowset".into(),
        args: Box::new(PyRep::Dict(vec![
            (PyRep::String("idName".into()), PyRep::String("a".into())),
            (
                PyRep::String("header".into()),
                PyRep::List(vec![PyRep::String("a".into())]),
            ),
            (
                PyRep::String("items".into()),
                PyRep::Dict(vec![(PyRep::Integer(1), PyRep::Integer(2))]),
            ),
        ])),
    };
    assert_eq!(decode(&encode(&irs_bad_items)).unwrap(), irs_bad_items);

    let set_from_list = PyRep::Object {
        type_name: "builtins.set".into(),
        args: Box::new(PyRep::List(vec![PyRep::Integer(5)])),
    };
    assert_eq!(
        decode(&encode(&set_from_list)).unwrap(),
        PyRep::PySet(vec![PyRep::Integer(5)])
    );
    let set_from_tuple_scalars = PyRep::Object {
        type_name: "set".into(),
        args: Box::new(PyRep::Tuple(vec![PyRep::Integer(6)])),
    };
    assert_eq!(
        decode(&encode(&set_from_tuple_scalars)).unwrap(),
        PyRep::PySet(vec![PyRep::Integer(6)])
    );

    // ObjectEx1 (`0x22`) Python reduce variants for `set` normalize to `PyRep::PySet`,
    // including 3-tuple `(cls, (items,), None)`, populated `list` slot, and `SAVE_FLAG` reuse.
    let set_reduce_3tuple = PyRep::ObjectEx {
        is_type_2: false,
        header: Box::new(PyRep::Tuple(vec![
            PyRep::Token("__builtin__.set".into()),
            PyRep::Tuple(vec![PyRep::List(vec![PyRep::Integer(7), PyRep::Integer(8)])]),
            PyRep::None,
        ])),
        list: Vec::new(),
        dict: Vec::new(),
    };
    assert_eq!(
        decode(&encode(&set_reduce_3tuple)).unwrap(),
        PyRep::PySet(vec![PyRep::Integer(7), PyRep::Integer(8)])
    );

    let set_in_objectex_list = PyRep::ObjectEx {
        is_type_2: false,
        header: Box::new(PyRep::Tuple(vec![
            PyRep::Token("builtins.set".into()),
            PyRep::Tuple(Vec::new()),
        ])),
        list: vec![PyRep::Integer(99)],
        dict: Vec::new(),
    };
    assert_eq!(
        decode(&encode(&set_in_objectex_list)).unwrap(),
        PyRep::PySet(vec![PyRep::Integer(99)])
    );

    // ObjectEx2 or non-empty dict is NOT collapsed into PySet.
    let obj_ex2_nonset = PyRep::ObjectEx {
        is_type_2: true,
        header: Box::new(PyRep::Tuple(vec![
            PyRep::Token("__builtin__.set".into()),
            PyRep::Tuple(vec![PyRep::List(vec![PyRep::Integer(1)])]),
        ])),
        list: Vec::new(),
        dict: Vec::new(),
    };
    assert_eq!(decode(&encode(&obj_ex2_nonset)).unwrap(), obj_ex2_nonset);

    let obj_ex1_with_dict = PyRep::ObjectEx {
        is_type_2: false,
        header: Box::new(PyRep::Tuple(vec![
            PyRep::Token("__builtin__.set".into()),
            PyRep::Tuple(vec![PyRep::List(vec![PyRep::Integer(1)])]),
        ])),
        list: Vec::new(),
        dict: vec![(PyRep::String("extra".into()), PyRep::Integer(2))],
    };
    assert_eq!(decode(&encode(&obj_ex1_with_dict)).unwrap(), obj_ex1_with_dict);

    // Saved stream element referencing an ObjectEx1 `__builtin__.set` preserves `PySet` + budget.
    let mut saved_set_wire = vec![MARSHAL_HEADER_BYTE, 1, 0, 0, 0, MarshalOpcode::PyTwoTuple as u8];
    let inner_set = encode(&PyRep::PySet(vec![PyRep::Integer(42)]));
    saved_set_wire.push(inner_set[5] | SAVE_FLAG);
    saved_set_wire.extend_from_slice(&inner_set[6..]);
    saved_set_wire.push(MarshalOpcode::PySavedStreamElement as u8);
    saved_set_wire.push(1);
    saved_set_wire.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(
        decode(&saved_set_wire).unwrap(),
        PyRep::Tuple(vec![
            PyRep::PySet(vec![PyRep::Integer(42)]),
            PyRep::PySet(vec![PyRep::Integer(42)]),
        ])
    );
}

#[test]
fn decode_error_branches_and_pack_dbrow_helper() {
    assert_eq!(decode(&[]), Err(ProtoError::UnexpectedEof));
    assert_eq!(decode(&[0x00, 0, 0, 0, 0]), Err(ProtoError::InvalidHeader(0x00)));
    assert_eq!(decode(&[MARSHAL_HEADER_BYTE, 0, 0]), Err(ProtoError::UnexpectedEof));

    // Small-window RFC 1950 zlib header (0x58 0x85: 0x5885 % 31 == 0) with invalid deflate payload
    assert!(matches!(
        decode(&[0x58, 0x85, 0xFF, 0xFF]),
        Err(ProtoError::ZlibError(_))
    ));

    // Save map out of bounds
    let bad_save = vec![
        MARSHAL_HEADER_BYTE,
        1,
        0,
        0,
        0,
        (MarshalOpcode::PyTrue as u8) | SAVE_FLAG,
        0,
        0,
        0,
        0, // slot 0 is invalid (1-based)
    ];
    assert_eq!(decode(&bad_save), Err(ProtoError::InvalidSaveReference(0)));

    let bad_ref = vec![
        MARSHAL_HEADER_BYTE,
        0,
        0,
        0,
        0,
        MarshalOpcode::PySavedStreamElement as u8,
        1,
    ];
    assert_eq!(decode(&bad_ref), Err(ProtoError::InvalidSaveReference(1)));

    assert_eq!(
        decode(&[MARSHAL_HEADER_BYTE, 0, 0, 0, 0, 0x3F]),
        Err(ProtoError::UnsupportedOpcode(0x3F))
    );

    // pack_dbrow helper covers all fixed & variable dbtype arms
    _keep_extract_col_defs_ref();
    let row = pack_dbrow(&[
        ("c_i8", 20, PyRep::Integer(10)),
        ("c_ui8", 21, PyRep::Integer(20)),
        ("c_ft", 64, PyRep::Integer(30)),
        ("c_cy", 6, PyRep::Integer(40)),
        ("c_r8", 5, PyRep::Real(1.25)),
        ("c_i4", 3, PyRep::Integer(-5)),
        ("c_ui4", 19, PyRep::Integer(6)),
        ("c_r4", 4, PyRep::Real(2.5)),
        ("c_i2", 2, PyRep::Integer(-7)),
        ("c_ui2", 18, PyRep::Integer(8)),
        ("c_i1", 16, PyRep::Integer(-9)),
        ("c_ui1", 17, PyRep::Integer(10)),
        ("c_b0", 11, PyRep::Bool(true)),
        ("c_b1", 11, PyRep::Bool(false)),
        ("c_str", 129, PyRep::String("packed".into())),
    ]);
    let enc = encode(&row);
    let dec = decode(&enc).unwrap();
    assert_eq!(dec, row);
    assert_eq!(dec.dbrow_get("c_i8"), Some(&PyRep::Integer(10)));
    assert_eq!(dec.dbrow_get("c_cy"), Some(&PyRep::Real(40.0)));
    assert_eq!(dec.dbrow_get("c_str"), Some(&PyRep::String("packed".into())));
}

#[test]
fn test_issue_413_pack_dbrow_emits_null_bitmap_and_roundtrips() {
    let row = pack_dbrow(&[
        ("id", 20, PyRep::Integer(42_001)),
        ("null_i8", 20, PyRep::None),
        ("score", 5, PyRep::Real(99.5)),
        ("null_r8", 5, PyRep::None),
        ("flag_true", 11, PyRep::Bool(true)),
        ("null_bool", 11, PyRep::None),
        ("name", 130, PyRep::String("Jita IV - Moon 4".into())),
        ("null_str", 130, PyRep::None),
    ]);
    let PyRep::DBRow {
        ref header,
        ref columns,
        ref raw_rle,
    } = row
    else {
        panic!("expected PyRep::DBRow");
    };
    assert_eq!(columns.len(), 8);
    let unpacked = crate::dbrow::try_unpack_packed_row_columns(header, raw_rle)
        .expect("pack_dbrow RLE must include full null-indicator bitmap");
    assert_eq!(unpacked[0], ("id".into(), PyRep::Integer(42_001)));
    assert_eq!(unpacked[1], ("null_i8".into(), PyRep::None));
    assert_eq!(unpacked[2], ("score".into(), PyRep::Real(99.5)));
    assert_eq!(unpacked[3], ("null_r8".into(), PyRep::None));
    assert_eq!(unpacked[4], ("flag_true".into(), PyRep::Bool(true)));
    assert_eq!(unpacked[5], ("null_bool".into(), PyRep::None));

    let wire = encode(&row);
    let decoded = decode(&wire).unwrap();
    assert_eq!(decoded.dbrow_get("id"), Some(&PyRep::Integer(42_001)));
    assert_eq!(decoded.dbrow_get("null_i8"), Some(&PyRep::None));
    assert_eq!(decoded.dbrow_get("score"), Some(&PyRep::Real(99.5)));
    assert_eq!(decoded.dbrow_get("null_r8"), Some(&PyRep::None));
    assert_eq!(decoded.dbrow_get("flag_true"), Some(&PyRep::Bool(true)));
    assert_eq!(decoded.dbrow_get("null_bool"), Some(&PyRep::None));
    assert_eq!(
        decoded.dbrow_get("name"),
        Some(&PyRep::String("Jita IV - Moon 4".into()))
    );
    assert_eq!(decoded.dbrow_get("null_str"), Some(&PyRep::None));
}

#[test]
fn test_issue_414_varinteger_9byte_u64_and_negative_sign_extension() {
    let wrap = |payload: &[u8]| -> Vec<u8> {
        let mut f = vec![0x7E_u8, 0, 0, 0, 0];
        f.extend_from_slice(payload);
        f
    };

    // 9-byte positive unsigned 64-bit integer with bit 63 set (e.g. 0x8000_0000_0000_0001)
    let high_u64: u64 = 0x8000_0000_0000_0001;
    let mut wire_9b = vec![MarshalOpcode::PyVarInteger as u8, 9];
    wire_9b.extend_from_slice(&high_u64.to_le_bytes());
    wire_9b.push(0x00);
    let decoded_9b = decode(&wrap(&wire_9b)).expect("9-byte unsigned PyVarInteger must decode");
    assert_eq!(decoded_9b, PyRep::Integer(high_u64 as i64));

    // Reject 9-byte PyVarInteger with invalid sign byte
    let mut bad_9b = vec![MarshalOpcode::PyVarInteger as u8, 9];
    bad_9b.extend_from_slice(&high_u64.to_le_bytes());
    bad_9b.push(0x01);
    assert!(decode(&wrap(&bad_9b)).is_err());

    // Negative 1-byte two's-complement integer (-1 = [0xFF])
    assert_eq!(
        decode(&wrap(&[MarshalOpcode::PyVarInteger as u8, 1, 0xFF])).unwrap(),
        PyRep::Integer(-1)
    );

    // Negative 2-byte two's-complement integer (-256 = [0x00, 0xFF])
    assert_eq!(
        decode(&wrap(&[MarshalOpcode::PyVarInteger as u8, 2, 0x00, 0xFF])).unwrap(),
        PyRep::Integer(-256)
    );

    // Negative 3-byte two's-complement integer (-100_000 = [0x60, 0x79, 0xFE])
    let neg_100k = (-100_000_i64).to_le_bytes();
    assert_eq!(
        decode(&wrap(&[
            MarshalOpcode::PyVarInteger as u8,
            3,
            neg_100k[0],
            neg_100k[1],
            neg_100k[2],
        ]))
        .unwrap(),
        PyRep::Integer(-100_000)
    );
}

#[test]
fn test_issue_415_quasar_packed_repeated_appends_across_chunks() {
    use crate::quasar::registry::DynamicValue;
    use crate::quasar::{DescriptorProto, FieldDescriptorProto, FieldLabel, FieldType};

    let mut reg = crate::quasar::registry::QuasarDescriptorRegistry::empty_with_builtins();
    reg.messages_by_full_name.insert(
        "test.PackedList".to_string(),
        DescriptorProto {
            name: "PackedList".to_string(),
            full_name: "test.PackedList".to_string(),
            fields: vec![FieldDescriptorProto {
                name: "ids".to_string(),
                number: 1,
                label: FieldLabel::Repeated,
                field_type: FieldType::Int32,
                type_name: String::new(),
                oneof_index: None,
                json_name: "ids".to_string(),
            }],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );

    // Two separate LengthDelimited records for field #1 (tag 0x0A): chunk1=[10, 20], chunk2=[30, 40]
    let wire = vec![0x0A, 2, 10, 20, 0x0A, 2, 30, 40];
    let msg = reg.decode_dynamic("test.PackedList", &wire).unwrap();
    assert_eq!(
        msg.fields.get(&1),
        Some(&DynamicValue::Repeated(vec![
            DynamicValue::Int32(10),
            DynamicValue::Int32(20),
            DynamicValue::Int32(30),
            DynamicValue::Int32(40),
        ]))
    );
}

#[test]
fn pack_dbrow_normalizes_cy_variants_unsigned_and_preserves_unknown_dbtypes() {
    let row = pack_dbrow(&[
        ("cy_int", 6, PyRep::Integer(40)),
        ("cy_frac", 6, PyRep::Real(12.3456)),
        ("cy_neg", 6, PyRep::Real(-98.7654)),
        ("cy_nan", 6, PyRep::Real(f64::NAN)),
        ("cy_inf", 6, PyRep::Real(f64::INFINITY)),
        ("cy_null", 6, PyRep::None),
        ("ui1_neg", 17, PyRep::Integer(-1)),
        ("ui2_neg", 18, PyRep::Integer(-1)),
        ("ui4_neg", 19, PyRep::Integer(-1)),
        ("unk_col", 999, PyRep::String("preserved".into())),
    ]);
    assert_eq!(row.dbrow_get("cy_int"), Some(&PyRep::Real(40.0)));
    assert_eq!(row.dbrow_get("cy_frac"), Some(&PyRep::Real(12.3456)));
    assert_eq!(row.dbrow_get("cy_neg"), Some(&PyRep::Real(-98.7654)));
    assert_eq!(row.dbrow_get("cy_nan"), Some(&PyRep::Real(0.0)));
    assert_eq!(row.dbrow_get("cy_inf"), Some(&PyRep::Real(0.0)));
    assert_eq!(row.dbrow_get("cy_null"), Some(&PyRep::None));
    assert_eq!(row.dbrow_get("ui1_neg"), Some(&PyRep::Integer(255)));
    assert_eq!(row.dbrow_get("ui2_neg"), Some(&PyRep::Integer(65_535)));
    assert_eq!(
        row.dbrow_get("ui4_neg"),
        Some(&PyRep::Integer(i64::from(u32::MAX)))
    );
    assert_eq!(
        row.dbrow_get("unk_col"),
        Some(&PyRep::String("preserved".into()))
    );

    // Wire roundtrip preserves all normalized fixed-width columns
    let dec = decode(&encode(&row)).unwrap();
    assert_eq!(dec.dbrow_get("cy_int"), Some(&PyRep::Real(40.0)));
    assert_eq!(dec.dbrow_get("cy_frac"), Some(&PyRep::Real(12.3456)));
    assert_eq!(dec.dbrow_get("cy_neg"), Some(&PyRep::Real(-98.7654)));
    assert_eq!(dec.dbrow_get("cy_nan"), Some(&PyRep::Real(0.0)));
    assert_eq!(dec.dbrow_get("cy_inf"), Some(&PyRep::Real(0.0)));
    assert_eq!(dec.dbrow_get("cy_null"), Some(&PyRep::None));
    assert_eq!(dec.dbrow_get("ui1_neg"), Some(&PyRep::Integer(255)));
    assert_eq!(dec.dbrow_get("ui2_neg"), Some(&PyRep::Integer(65_535)));
    assert_eq!(
        dec.dbrow_get("ui4_neg"),
        Some(&PyRep::Integer(i64::from(u32::MAX)))
    );
}

#[test]
fn is_zlib_stream_header_and_marshal_decode_error_arms_exhaustive() {
    // Direct boundary tests on is_zlib_stream_header
    assert!(!is_zlib_stream_header(&[]));
    assert!(!is_zlib_stream_header(&[0x58]));
    assert!(is_zlib_stream_header(&[crate::ZLIB_HEADER_BYTE]));
    assert!(is_zlib_stream_header(&[0x58, 0x85])); // (0x58 << 8 | 0x85) == 22661 == 31 * 731
    assert!(is_zlib_stream_header(&[0x78, 0x9C])); // CM=8, CINFO=7 (window <= 32K)
    assert!(!is_zlib_stream_header(&[0x58, 0x86])); // % 31 != 0
    assert!(!is_zlib_stream_header(&[0x88, 0x13])); // CINFO=8 (> 7) despite % 31 == 0
    assert!(!is_zlib_stream_header(&[0x59, 0x67])); // CM=9 (!= 8) despite % 31 == 0
    assert!(!is_zlib_stream_header(&[MARSHAL_HEADER_BYTE, 0, 0, 0, 0]));

    // Valid zlib stream roundtrip via encode_zlib -> decode
    let sample = PyRep::Tuple(vec![PyRep::Integer(12345), PyRep::String("zlib-ok".into())]);
    let compressed = encode_zlib(&sample).unwrap();
    assert_eq!(decode(&compressed).unwrap(), sample);

    // FrameTooLarge on outer slice and on inflated stream exceeding max_inflate_bytes
    assert_eq!(
        decode_with_limits(&[MARSHAL_HEADER_BYTE, 0, 0, 0, 0, MarshalOpcode::PyNone as u8], 3, 100),
        Err(ProtoError::FrameTooLarge(6))
    );
    let big_compressed = encode_zlib(&PyRep::String("a".repeat(256))).unwrap();
    assert!(matches!(
        decode_with_limits(&big_compressed, big_compressed.len(), 100),
        Err(ProtoError::FrameTooLarge(_))
    ));

    // TrailingBytes when extra bytes follow the root value before save_map
    assert_eq!(
        decode(&[
            MARSHAL_HEADER_BYTE,
            0,
            0,
            0,
            0,
            MarshalOpcode::PyNone as u8,
            MarshalOpcode::PyTrue as u8,
        ]),
        Err(ProtoError::TrailingBytes(1))
    );

    // CollectionTooLarge when save_count > MAX_COLLECTION_LEN
    let too_many_saves = (crate::MAX_COLLECTION_LEN as u32) + 1;
    let mut bad_save_cnt = vec![MARSHAL_HEADER_BYTE];
    bad_save_cnt.extend_from_slice(&too_many_saves.to_le_bytes());
    bad_save_cnt.push(MarshalOpcode::PyNone as u8);
    assert_eq!(
        decode(&bad_save_cnt),
        Err(ProtoError::CollectionTooLarge(too_many_saves as usize))
    );

    // InvalidUtf8 on PyWStringUTF8 with invalid UTF-8 byte 0xFF
    assert!(matches!(
        decode(&[
            MARSHAL_HEADER_BYTE,
            0,
            0,
            0,
            0,
            MarshalOpcode::PyWStringUTF8 as u8,
            1,
            0xFF,
        ]),
        Err(ProtoError::Utf8(_))
    ));

    // RecursionLimitExceeded on deeply nested PyOneTuple (> MAX_RECURSION_DEPTH)
    let mut deep = vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0];
    deep.extend(std::iter::repeat_n(
        MarshalOpcode::PyOneTuple as u8,
        crate::MAX_RECURSION_DEPTH + 2,
    ));
    deep.push(MarshalOpcode::PyNone as u8);
    assert_eq!(decode(&deep), Err(ProtoError::RecursionLimitExceeded));

    // NodeBudgetExceeded when max_nodes is exhausted
    assert_eq!(
        decode_with_limits(
            &encode(&PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(2)])),
            1024,
            1,
        ),
        Err(ProtoError::NodeBudgetExceeded)
    );
}

#[test]
fn v24_object_caching_classic_classes_use_py_object_and_remap_legacy_names() {
    let cmcr_state = PyRep::Tuple(vec![
        PyRep::Dict(vec![(
            PyRep::String("versionCheck".into()),
            PyRep::Tuple(vec![PyRep::String("always".into()), PyRep::None, PyRep::None]),
        )]),
        PyRep::SubStream(Box::new(PyRep::Tuple(vec![PyRep::Integer(1)]))),
        PyRep::List(vec![PyRep::Integer(100), PyRep::Integer(200)]),
    ]);
    let co_state = PyRep::Tuple(vec![
        PyRep::Tuple(vec![PyRep::Integer(100), PyRep::Integer(200)]),
        PyRep::None,
        PyRep::Integer(888_444),
        PyRep::Integer(1),
        PyRep::Buffer(vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0, MarshalOpcode::PyNone as u8]),
        PyRep::Integer(0),
        PyRep::String("config.Units".into()),
    ]);
    let hint_state = PyRep::Tuple(vec![
        PyRep::String("config.Units".into()),
        PyRep::Integer(888_444),
        PyRep::Tuple(vec![PyRep::Integer(100), PyRep::Integer(200)]),
    ]);

    for (legacy, v24, state) in [
        (
            "objectCaching.CachedMethodCallResult",
            V24_CACHED_METHOD_CALL_RESULT_CLASS,
            cmcr_state,
        ),
        ("objectCaching.CachedObject", V24_CACHED_OBJECT_CLASS, co_state),
        ("util.CachedObject", V24_CACHE_HINT_CLASS, hint_state),
    ] {
        let canonical_rep = PyRep::Object {
            type_name: v24.into(),
            args: Box::new(state.clone()),
        };
        let wire = encode(&canonical_rep);
        assert_eq!(wire[5], MarshalOpcode::PyObject as u8, "{v24} must encode as Op_PyObject (0x17)");
        assert_eq!(wire[6], MarshalOpcode::PyShortString as u8, "{v24} class name must be plain string");
        assert_eq!(decode(&wire).unwrap(), canonical_rep);

        let legacy_rep = PyRep::Object {
            type_name: legacy.into(),
            args: Box::new(state),
        };
        let legacy_wire = encode(&legacy_rep);
        assert_eq!(legacy_wire, wire, "{legacy} must remap to {v24} on the wire");
        let prefix = b"carbon.common.script.net.";
        for (idx, w) in legacy_wire.windows(legacy.len()).enumerate() {
            if w == legacy.as_bytes() {
                assert!(
                    v24.starts_with("carbon.common.script.net.")
                        && idx >= prefix.len()
                        && &legacy_wire[idx - prefix.len()..idx] == prefix,
                    "wire bytes contained unprefixed legacy class {legacy} at offset {idx}"
                );
            }
        }
    }
}

#[test]
fn try_encode_enforces_depth_collection_and_frame_limits() {
    let normal = PyRep::Tuple(vec![PyRep::Integer(6), PyRep::String("ok".into())]);
    assert_eq!(try_encode(&normal).unwrap(), encode(&normal));

    let mut deep = PyRep::None;
    for _ in 0..=MAX_RECURSION_DEPTH {
        deep = PyRep::Tuple(vec![deep]);
    }
    assert_eq!(try_encode(&deep), Err(ProtoError::RecursionLimitExceeded));

    let mut deep_sub = PyRep::None;
    for _ in 0..=MAX_RECURSION_DEPTH {
        deep_sub = PyRep::SubStream(Box::new(deep_sub));
    }
    assert_eq!(
        try_encode(&deep_sub),
        Err(ProtoError::RecursionLimitExceeded)
    );

    let too_many = PyRep::List(vec![PyRep::None; MAX_COLLECTION_LEN + 1]);
    assert_eq!(
        try_encode(&too_many),
        Err(ProtoError::CollectionTooLarge(MAX_COLLECTION_LEN + 1))
    );

    let big_bytes = PyRep::Bytes(vec![b'a'; 128]);
    assert!(matches!(
        try_encode_with_limits(&big_bytes, 64),
        Err(ProtoError::FrameTooLarge(_))
    ));

    let big_sub = PyRep::SubStream(Box::new(PyRep::Bytes(vec![b'b'; 128])));
    assert!(matches!(
        try_encode_with_limits(&big_sub, 64),
        Err(ProtoError::FrameTooLarge(_))
    ));
}

#[test]
fn decode_partial_call_header_recovers_source_from_corrupted_call_req_payload() {
    let source = PyRep::Object {
        type_name: "carbon.common.script.net.machoNetAddress.MachoAddress".into(),
        args: Box::new(PyRep::Tuple(vec![
            PyRep::Integer(2),
            PyRep::Integer(101),
            PyRep::Integer(77),
            PyRep::None,
        ])),
    };
    let dest = PyRep::Object {
        type_name: "carbon.common.script.net.machoNetAddress.MachoAddress".into(),
        args: Box::new(PyRep::Tuple(vec![
            PyRep::Integer(8),
            PyRep::ascii_bytes("stationSvc"),
            PyRep::Integer(0),
        ])),
    };
    let call_req = PyRep::Object {
        type_name: "carbon.common.script.net.machoNetPacket.CallReq".into(),
        args: Box::new(PyRep::Tuple(vec![
            PyRep::Integer(6),
            source.clone(),
            dest,
            PyRep::Integer(9001),
            PyRep::Tuple(vec![PyRep::String("payload_marker_12345".into())]),
            PyRep::Dict(Vec::new()),
        ])),
    };

    let raw = encode(&call_req);
    let truncated = &raw[..raw.len() - 12];
    assert!(decode_with_limits(truncated, MAX_FRAME_SIZE, MAX_DECODED_NODES).is_err());
    assert_eq!(
        decode_partial_call_header(truncated, MAX_FRAME_SIZE, MAX_DECODED_NODES),
        Some(PyRep::Tuple(vec![PyRep::Integer(6), source.clone()]))
    );

    let mut bad_opcode = raw.clone();
    // Corrupt the trailing empty Dict opcode (`raw.len() - 2`) with an invalid marshal opcode.
    let tail = bad_opcode.len() - 2;
    bad_opcode[tail] = 0x3E;
    assert!(decode_with_limits(&bad_opcode, MAX_FRAME_SIZE, MAX_DECODED_NODES).is_err());
    assert_eq!(
        decode_partial_call_header(&bad_opcode, MAX_FRAME_SIZE, MAX_DECODED_NODES),
        Some(PyRep::Tuple(vec![PyRep::Integer(6), source.clone()]))
    );

    let zlib_bad = {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&bad_opcode).unwrap();
        enc.finish().unwrap()
    };
    assert!(decode_with_limits(&zlib_bad, MAX_FRAME_SIZE, MAX_DECODED_NODES).is_err());
    assert_eq!(
        decode_partial_call_header(&zlib_bad, MAX_FRAME_SIZE, MAX_DECODED_NODES),
        Some(PyRep::Tuple(vec![PyRep::Integer(6), source]))
    );

    assert_eq!(
        decode_partial_call_header(b"not_marshal", MAX_FRAME_SIZE, MAX_DECODED_NODES),
        None
    );
    let mut bad_save = vec![MARSHAL_HEADER_BYTE];
    bad_save.extend_from_slice(&((MAX_COLLECTION_LEN as u32) + 1).to_le_bytes());
    assert_eq!(
        decode_partial_call_header(&bad_save, MAX_FRAME_SIZE, MAX_DECODED_NODES),
        None
    );
}

#[test]
fn issue_1479_iterative_pyrep_ops_and_bounded_encode_survive_small_stack() {
    // Run on a tiny 256 KiB stack where deep recursive traversal/encoding would overflow immediately.
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            const DEEP: usize = 20_000;
            let mut deep_dict_chain =
                PyRep::Dict(vec![(PyRep::String("needle".into()), PyRep::Integer(42))]);
            for i in 0..DEEP {
                deep_dict_chain = match i % 3 {
                    0 => PyRep::Tuple(vec![deep_dict_chain]),
                    1 => PyRep::Object {
                        type_name: "Custom".into(),
                        args: Box::new(deep_dict_chain),
                    },
                    _ => PyRep::ObjectEx {
                        is_type_2: true,
                        header: Box::new(deep_dict_chain),
                        list: Vec::new(),
                        dict: Vec::new(),
                    },
                };
            }

            assert_eq!(deep_dict_chain.node_count(), DEEP + 3);
            assert_eq!(deep_dict_chain.dict_get("needle"), Some(&PyRep::Integer(42)));

            let mut deep = PyRep::SubStruct(Box::new(PyRep::SubStream(Box::new(deep_dict_chain))));
            deep = PyRep::ChecksumedStream {
                checksum: 0x1234_5678,
                body: Box::new(deep),
            };

            let cloned = deep.clone();
            assert_eq!(deep, cloned);

            let dbg = format!("{deep:?}");
            assert!(dbg.contains("Integer(42)"));

            assert_eq!(try_encode(&deep), Err(ProtoError::RecursionLimitExceeded));
            assert_eq!(encode_zlib(&deep), Err(ProtoError::RecursionLimitExceeded));
            // Infallible `encode` enforces `MAX_ENCODE_DEPTH` iteratively and returns empty rather
            // than overflowing the stack or allocating an unbounded frame.
            assert!(encode(&deep).is_empty());

            deep.drop_iterative();
            cloned.drop_iterative();

            // Verify `encode` and `encode_zlib` frame-byte limits.
            let over_wire_max = PyRep::Bytes(vec![0u8; MAX_FRAME_SIZE + 1]);
            assert!(matches!(
                encode_zlib(&over_wire_max),
                Err(ProtoError::FrameTooLarge(_))
            ));
            let over_encode_max = PyRep::Bytes(vec![0u8; MAX_ENCODE_FRAME_BYTES + 1]);
            assert!(encode(&over_encode_max).is_empty());

            // Verify `decode_partial_call_header` rejects saved-element height amplification cleanly.
            let mut partial_amp = vec![MARSHAL_HEADER_BYTE];
            partial_amp.extend_from_slice(&1u32.to_le_bytes());
            partial_amp.push(MarshalOpcode::PyTwoTuple as u8);
            partial_amp.push((MarshalOpcode::PyOneTuple as u8) | SAVE_FLAG);
            partial_amp.resize(partial_amp.len() + 62, MarshalOpcode::PyOneTuple as u8);
            partial_amp.push(MarshalOpcode::PyNone as u8); // slot 1 height = 63
            partial_amp.push(MarshalOpcode::PyOneTuple as u8); // depth 1
            partial_amp.push(MarshalOpcode::PySavedStreamElement as u8); // depth 2 + 63 = 65 > 64
            partial_amp.push(1);
            partial_amp.extend_from_slice(&1u32.to_le_bytes());
            assert_eq!(
                decode_partial_call_header(&partial_amp, MAX_FRAME_SIZE, MAX_DECODED_NODES),
                None
            );

            // Verify 64 nested `PySubStream` frames decode & drop cleanly on the 256 KiB stack,
            // while 65 nested frames fail cleanly with `RecursionLimitExceeded`.
            let wrap_substream = |inner: &[u8]| {
                let mut out = vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0, MarshalOpcode::PySubStream as u8];
                if inner.len() < 0xFF {
                    out.push(inner.len() as u8);
                } else {
                    out.push(0xFF);
                    out.extend_from_slice(&(inner.len() as u32).to_le_bytes());
                }
                out.extend_from_slice(inner);
                out
            };
            let mut nested_sub = vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0, MarshalOpcode::PyOneInteger as u8];
            for _ in 0..MAX_RECURSION_DEPTH {
                nested_sub = wrap_substream(&nested_sub);
            }
            let decoded_sub = decode(&nested_sub).expect("64 nested substreams must decode");
            drop(decoded_sub);
            let over_nested_sub = wrap_substream(&nested_sub);
            assert!(matches!(
                decode(&over_nested_sub),
                Err(ProtoError::RecursionLimitExceeded)
            ));
        })
        .expect("spawn stack-bounded test thread");

    handle.join().expect("deep iterative test thread panicked or overflowed");
}

#[test]
fn depth_64_valid_roundtrip_and_depth_65_rejection_survive_small_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut depth_64 = PyRep::Integer(77);
            for i in 0..MAX_RECURSION_DEPTH {
                depth_64 = match i % 4 {
                    0 => PyRep::Tuple(vec![depth_64]),
                    1 => PyRep::List(vec![depth_64]),
                    2 => PyRep::SubStruct(Box::new(depth_64)),
                    _ => PyRep::SubStream(Box::new(depth_64)),
                };
            }
            let wire = try_encode(&depth_64).expect("exact depth 64 must encode");
            assert_eq!(encode(&depth_64), wire);
            let zwire = encode_zlib(&depth_64).expect("exact depth 64 must zlib-encode");
            assert_eq!(decode(&wire).expect("depth 64 wire decodes"), depth_64);
            assert_eq!(decode(&zwire).expect("depth 64 zlib decodes"), depth_64);

            let depth_65 = PyRep::Tuple(vec![depth_64]);
            assert_eq!(try_encode(&depth_65), Err(ProtoError::RecursionLimitExceeded));
            assert_eq!(encode_zlib(&depth_65), Err(ProtoError::RecursionLimitExceeded));

            // Infallible `encode` uses `MAX_ENCODE_DEPTH` (128), so depth 65 encodes to wire
            // (which `decode` still rejects at `MAX_RECURSION_DEPTH`), while depth 129 returns empty.
            let depth_65_wire = encode(&depth_65);
            assert!(!depth_65_wire.is_empty());
            assert_eq!(decode(&depth_65_wire), Err(ProtoError::RecursionLimitExceeded));

            let mut depth_128 = depth_65;
            for _ in (MAX_RECURSION_DEPTH + 1)..MAX_ENCODE_DEPTH {
                depth_128 = PyRep::Tuple(vec![depth_128]);
            }
            assert!(
                !encode(&depth_128).is_empty(),
                "infallible encode accepts up to MAX_ENCODE_DEPTH ({MAX_ENCODE_DEPTH})"
            );
            let depth_129 = PyRep::Tuple(vec![depth_128]);
            assert!(
                encode(&depth_129).is_empty(),
                "infallible encode rejects depth > MAX_ENCODE_DEPTH with an empty frame"
            );
        })
        .expect("spawn depth-64 small-stack test thread");

    handle.join().expect("depth-64 small-stack test thread panicked");
}

#[test]
fn write_size_ex_dbrow_caps_and_pre_push_error_cleanliness() {
    // 1. `write_size_ex` encodes `u32::MAX` cleanly and rejects `> u32::MAX` without partial `0xFF`.
    let mut out_max = Vec::new();
    write_size_ex(&mut out_max, u32::MAX as usize).expect("u32::MAX fits in 32-bit size_ex");
    assert_eq!(out_max, vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

    #[cfg(target_pointer_width = "64")]
    {
        let over_u32 = (u32::MAX as usize) + 1;
        let mut out_over = vec![0xAA];
        assert_eq!(
            write_size_ex(&mut out_over, over_u32),
            Err(ProtoError::FrameTooLarge(over_u32))
        );
        assert_eq!(out_over, vec![0xAA], "rejected write_size_ex must not leave partial 0xFF");
    }

    // 2. `PyRep::DBRow` rejects oversized `columns.len()`, oversized `expected_bytes`, and
    //    insufficient frame room BEFORE packing columns.
    let too_many_cols = PyRep::DBRow {
        header: Box::new(PyRep::None),
        columns: vec![("c".into(), PyRep::None); MAX_COLLECTION_LEN + 1],
        raw_rle: Vec::new(),
    };
    assert_eq!(
        try_encode(&too_many_cols),
        Err(ProtoError::CollectionTooLarge(MAX_COLLECTION_LEN + 1))
    );
    assert_eq!(
        encode_zlib(&too_many_cols),
        Err(ProtoError::CollectionTooLarge(MAX_COLLECTION_LEN + 1))
    );

    let over_expected_defs: Vec<(&str, crate::DbColumnType)> =
        vec![("c", crate::DbColumnType::I8); 16_132];
    let over_expected_row = crate::DBRowDescriptor::new(over_expected_defs)
        .build_dbrow(vec![PyRep::Integer(1); 16_132]);
    assert_eq!(
        try_encode(&over_expected_row),
        Err(ProtoError::CollectionTooLarge(MAX_COLLECTION_LEN + 1))
    );

    let medium_defs: Vec<(&str, crate::DbColumnType)> =
        vec![("c", crate::DbColumnType::I8); 32];
    let medium_row =
        crate::DBRowDescriptor::new(medium_defs).build_dbrow(vec![PyRep::Integer(1); 32]);
    let exact_wire_len = encode(&medium_row).len();
    assert!(
        try_encode_with_limits(&medium_row, exact_wire_len).is_ok(),
        "DBRow fitting exact wire budget ({exact_wire_len} bytes) must succeed"
    );
    assert_eq!(
        try_encode_with_limits(&medium_row, exact_wire_len - 1),
        Err(ProtoError::FrameTooLarge(exact_wire_len))
    );

    // Compressible zero-RLE `DBRow` whose unpacked `expected_bytes` (800 B = 100 * 8B I8) exceeds
    // its compressed wire size must still succeed when `max_frame_bytes == wire_len`.
    let zero_defs: Vec<(&str, crate::DbColumnType)> =
        vec![("a", crate::DbColumnType::I8); 100];
    let zero_row =
        crate::DBRowDescriptor::new(zero_defs).build_dbrow(vec![PyRep::Integer(0); 100]);
    let zero_wire_len = encode(&zero_row).len();
    assert!(
        zero_wire_len < 800,
        "expected compressed zero-RLE wire length ({zero_wire_len}) < 800 unpacked bytes"
    );
    assert!(
        try_encode_with_limits(&zero_row, zero_wire_len).is_ok(),
        "zero-RLE compressible DBRow fitting compressed wire budget must not be falsely rejected"
    );

    let fits_near_full = PyRep::Tuple(vec![
        PyRep::Bytes(vec![b'x'; MAX_FRAME_SIZE - exact_wire_len - 16]),
        medium_row.clone(),
    ]);
    assert!(try_encode(&fits_near_full).is_ok());

    let overflows_near_full = PyRep::Tuple(vec![
        PyRep::Bytes(vec![b'x'; MAX_FRAME_SIZE - exact_wire_len + 32]),
        medium_row,
    ]);
    assert!(matches!(
        try_encode(&overflows_near_full),
        Err(ProtoError::FrameTooLarge(_))
    ));

    // 3. Depth/collection/room checks run before first push so `EncoderState::frames[0]` is
    //    untouched on header check failure (`encode_rep_into_iter` leaves caller's `out` empty).
    let mut existing = vec![0x7E, 0, 0, 0, 0];
    let over_depth_sub = {
        let mut r = PyRep::None;
        for _ in 0..=MAX_RECURSION_DEPTH {
            r = PyRep::Tuple(vec![r]);
        }
        PyRep::Rowset {
            columns: vec!["a".into()],
            rows: vec![vec![r]],
        }
    };
    assert_eq!(
        encode_rep_into_iter(&over_depth_sub, &mut existing, EncodeLimits::strict(MAX_FRAME_SIZE)),
        Err(ProtoError::RecursionLimitExceeded)
    );
    assert!(existing.is_empty());

    let failing_headers = [
        PyRep::SubStream(Box::new(PyRep::None)),
        PyRep::KeyVal([("k".into(), PyRep::Integer(1))].into_iter().collect()),
        PyRep::Rowset {
            columns: vec!["c".into()],
            rows: vec![vec![PyRep::Integer(1)]],
        },
        PyRep::PySet(vec![PyRep::Integer(1)]),
    ];
    for rep in &failing_headers {
        let mut small_state =
            EncoderState::new(vec![0x7E, 0, 0, 0, 0], EncodeLimits::strict(8)).unwrap();
        let mut work = Vec::new();
        assert!(matches!(
            expand_encode_rep(rep, 0, &mut small_state, &mut work),
            Err(ProtoError::FrameTooLarge(_))
        ));
        assert_eq!(
            small_state.frames[0],
            vec![0x7E, 0, 0, 0, 0],
            "failed header check must not leave a partial or dangling opcode"
        );
    }
}

#[test]
fn varint_9byte_negative_sign_check_checksumed_doc_and_rowset_set_depth_parity() {
    let wrap = |payload: &[u8]| -> Vec<u8> {
        let mut f = vec![MARSHAL_HEADER_BYTE, 0, 0, 0, 0];
        f.extend_from_slice(payload);
        f
    };

    // 1. Reject 9-byte negative varints `< -2^63` (`input[8] == 0xFF` with bit 7 of `input[7]` clear)
    //    instead of silently wrapping them to positive `i64`.
    let non_sign_ext_neg = [
        MarshalOpcode::PyVarInteger as u8,
        9,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0x7F,
        0xFF, // -2^63 - 1
    ];
    assert_eq!(
        decode(&wrap(&non_sign_ext_neg)),
        Err(ProtoError::UnexpectedEof)
    );

    let non_sign_ext_neg_zero_msb = [
        MarshalOpcode::PyVarInteger as u8,
        9,
        0x00,
        0,
        0,
        0,
        0,
        0,
        0,
        0x00,
        0xFF,
    ];
    assert_eq!(
        decode(&wrap(&non_sign_ext_neg_zero_msb)),
        Err(ProtoError::UnexpectedEof)
    );

    // Accept valid sign-extended 9-byte negative varints (`i64::MIN` and `-1`)
    let min_i64_9b = [
        MarshalOpcode::PyVarInteger as u8,
        9,
        0x00,
        0,
        0,
        0,
        0,
        0,
        0,
        0x80,
        0xFF,
    ];
    assert_eq!(decode(&wrap(&min_i64_9b)), Ok(PyRep::Integer(i64::MIN)));

    let minus_one_9b = [
        MarshalOpcode::PyVarInteger as u8,
        9,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
    ];
    assert_eq!(decode(&wrap(&minus_one_9b)), Ok(PyRep::Integer(-1)));

    // 2. Documented unverified `PyChecksumedStream`: preserves arbitrary 32-bit checksum tags verbatim.
    let chk = PyRep::ChecksumedStream {
        checksum: 0xCAFE_BABE,
        body: Box::new(PyRep::String("unverified-tag".into())),
    };
    assert_eq!(decode(&try_encode(&chk).unwrap()), Ok(chk));

    // 3. Direct `Rowset` and `PySet`/`Set` encoding uses exact wire depth (no synthetic PyRep wrapper
    //    overhead): depth 60 with scalar leaf elements (wire depth 64) succeeds on both encode and
    //    decode, while depth 61 (wire depth 65) fails cleanly.
    let wrap_tuples = |mut inner: PyRep, count: usize| -> PyRep {
        for _ in 0..count {
            inner = PyRep::Tuple(vec![inner]);
        }
        inner
    };

    let rs = PyRep::Rowset {
        columns: vec!["id".into()],
        rows: vec![vec![PyRep::Integer(42)]],
    };
    let rs_60 = wrap_tuples(rs.clone(), 60);
    let rs_wire = try_encode(&rs_60).expect("Rowset at depth 60 (wire depth 64) must encode");
    assert_eq!(decode(&rs_wire), Ok(rs_60));
    let rs_61 = wrap_tuples(rs, 61);
    assert_eq!(try_encode(&rs_61), Err(ProtoError::RecursionLimitExceeded));

    let pyset = PyRep::PySet(vec![PyRep::Integer(99)]);
    let set_60 = wrap_tuples(pyset.clone(), 60);
    let set_wire = try_encode(&set_60).expect("PySet at depth 60 (wire depth 64) must encode");
    assert_eq!(decode(&set_wire), Ok(set_60));
    let set_61 = wrap_tuples(pyset, 61);
    assert_eq!(try_encode(&set_61), Err(ProtoError::RecursionLimitExceeded));

    let set_alias_60 = wrap_tuples(PyRep::Set(vec![PyRep::Integer(99)]), 60);
    assert_eq!(try_encode(&set_alias_60).unwrap(), set_wire);
}


