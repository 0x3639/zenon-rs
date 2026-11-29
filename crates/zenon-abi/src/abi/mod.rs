//! Zenon Ethereum-style ABI encoder/decoder with exact Go behavioral parity.
//!
//! 1:1 port of Go `vm/abi/` (`abi.go`, `argument.go`, `error.go`, `method.go`, `numbers.go`,
//! `pack.go`, `reflect.go`, `type.go`, `unpack.go`, `variable.go`).

pub mod argument;
pub mod contract;
pub mod error;
pub mod go_string;
pub mod method;
pub mod numbers;
pub mod pack;
pub mod type_def;
pub mod unpack;
pub mod value;
pub mod variable;

pub use argument::{capitalise, Argument, Arguments};
pub use contract::AbiContract;
pub use error::AbiError;
pub use go_string::{go_strings_to_lower, go_utf8_lossy, GoString};
pub use method::Method;
pub use numbers::{left_pad_bytes, padded_big_bytes, right_pad_bytes, u256, WORD_SIZE};
pub use pack::{pack_value, type_check};
pub use type_def::{AbiType, AbiTypeKind};
pub use unpack::to_abi_value;
pub use value::AbiValue;
pub use variable::Variable;

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;
    use num_integer::Integer;
    use zenon_common::types::{
        Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE, PILLAR_CONTRACT,
        QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZENON_TOKEN_STANDARD_SIZE,
    };

    use super::unpack::read_fixed_bytes;
    use super::*;

    fn expected_u256(n: &BigInt) -> [u8; WORD_SIZE] {
        let modulus = BigInt::from(1u8) << 256usize;
        let reduced = n.mod_floor(&modulus);
        let (_, raw) = reduced.to_bytes_be();
        let mut out = [0u8; WORD_SIZE];
        if !raw.is_empty() && !(raw.len() == 1 && raw[0] == 0) {
            out[WORD_SIZE - raw.len()..].copy_from_slice(&raw);
        }
        out
    }

    fn u256_cases() -> Vec<BigInt> {
        let two256 = BigInt::from(1u8) << 256usize;
        vec![
            BigInt::from(0),
            BigInt::from(5),
            &two256 - BigInt::from(1),
            two256.clone(),
            &two256 + BigInt::from(7),
            BigInt::from(-1),
            BigInt::from(-2),
            -&two256,
            -(&two256 + BigInt::from(1)),
        ]
    }

    // Port of vm/abi/error_test.go::TestErrorMessagesRenderSaneValues
    #[test]
    fn test_error_messages_render_sane_values() {
        let err1 = AbiError::ArrayOffsetOverflow {
            offset: 32 + WORD_SIZE * 2,
            output_len: 8,
        };
        assert_eq!(
            err1.to_string(),
            "abi: cannot marshal in to go array: offset 96 would go over slice boundary (len=8)"
        );

        let err2 = AbiError::InsufficientLength {
            output_len: 8,
            require: 4 + WORD_SIZE,
        };
        assert_eq!(
            err2.to_string(),
            "abi: cannot marshal in to go type: length insufficient 8 require 36"
        );
    }

    // Port of vm/abi/pack_bounds_test.go
    #[test]
    fn test_u256_does_not_mutate_and_matches_oracle() {
        const PACK_BOUNDS_ABI: &str = r#"[
            {"type":"function","name":"take","inputs":[{"name":"n","type":"uint256"}]},
            {"type":"variable","name":"held","inputs":[{"name":"n","type":"int256"}]}
        ]"#;
        let contract = AbiContract::from_json_panic(PACK_BOUNDS_ABI);
        for n in u256_cases() {
            let want = expected_u256(&n);
            let before = n.to_string();
            let got = u256(&n);
            assert_eq!(got, want);
            assert_eq!(n.to_string(), before);

            let method_data = contract
                .pack_method("take", &[AbiValue::BigInt(n.clone())])
                .unwrap();
            assert_eq!(&method_data[4..], &want[..]);

            let var_data = contract
                .pack_variable("held", &[AbiValue::BigInt(n.clone())])
                .unwrap();
            assert_eq!(&var_data[..], &want[..]);
        }
    }

    #[test]
    fn test_new_type_fixed_bytes_width() {
        for ok in ["bytes1", "bytes20", "bytes32", "bytes"] {
            assert!(AbiType::new(ok).is_ok(), "expected {ok} to parse");
        }
        for bad in ["bytes0", "bytes33", "bytes64", "bytes1000"] {
            assert!(AbiType::new(bad).is_err(), "expected {bad} to fail");
        }
    }

    #[test]
    fn test_fixed_bytes_roundtrip_and_bounds() {
        let typ = AbiType::new("bytes32").unwrap();
        let input: Vec<u8> = (1u8..=32).collect();
        let packed = pack_value(&typ, &AbiValue::FixedBytes(input.clone())).unwrap();
        assert_eq!(packed.len(), WORD_SIZE);
        let decoded = to_abi_value(0, &typ, &packed).unwrap();
        assert_eq!(decoded, AbiValue::FixedBytes(input));

        // Hand-built invalid widths rejected cleanly without panicking.
        let output: Vec<u8> = (0u8..96).collect();
        let wide_64 = AbiType {
            elem: None,
            size: 64,
            kind: AbiTypeKind::FixedBytes,
            string_kind: "bytes64".to_owned(),
        };
        assert_eq!(
            read_fixed_bytes(&wide_64, &output[32..64]),
            Err(AbiError::FixedBytesTooWide)
        );
        assert_eq!(
            read_fixed_bytes(&wide_64, &[0u8; 32]),
            Err(AbiError::FixedBytesTooWide)
        );

        let wide_33 = AbiType {
            elem: None,
            size: 33,
            kind: AbiTypeKind::FixedBytes,
            string_kind: "bytes33".to_owned(),
        };
        assert_eq!(
            read_fixed_bytes(&wide_33, &output[..64]),
            Err(AbiError::FixedBytesTooWide)
        );

        let w20 = AbiType::new("bytes20").unwrap();
        assert_eq!(
            read_fixed_bytes(&w20, &output[..19]),
            Err(AbiError::FixedBytesInputShort)
        );
        assert_eq!(
            read_fixed_bytes(&w20, &output[32..64]).unwrap(),
            AbiValue::FixedBytes(output[32..52].to_vec())
        );
    }

    #[test]
    fn test_bytes_padding() {
        let short = AbiType::new("bytes4").unwrap();
        let packed = pack_value(&short, &AbiValue::FixedBytes(vec![1, 2, 3, 4])).unwrap();
        let mut want = vec![1, 2, 3, 4];
        want.resize(WORD_SIZE, 0);
        assert_eq!(packed, want);

        let dynamic = AbiType::new("bytes").unwrap();
        let payload = vec![0xabu8; 40];
        let packed = pack_value(&dynamic, &AbiValue::Bytes(payload.clone())).unwrap();
        let mut want_dyn = vec![0u8; WORD_SIZE];
        want_dyn[WORD_SIZE - 1] = 40;
        want_dyn.extend_from_slice(&payload);
        want_dyn.extend_from_slice(&[0u8; 24]);
        assert_eq!(packed, want_dyn);
    }

    #[test]
    fn test_new_type_array_bracket_grammar() {
        let accepted = [
            ("uint8[5]", AbiTypeKind::Array, 5),
            ("uint8[]", AbiTypeKind::Slice, 0),
            ("address[2]", AbiTypeKind::Array, 2),
            ("bytes32[]", AbiTypeKind::Slice, 0),
            ("uint8[0005]", AbiTypeKind::Array, 5),
            ("bytes[]", AbiTypeKind::Slice, 0),
            ("bytes[2]", AbiTypeKind::Array, 2),
        ];
        for (decl, kind, size) in accepted {
            let typ = AbiType::new(decl).unwrap();
            assert_eq!(typ.kind, kind);
            assert_eq!(typ.size, size);
        }
        let rejected = [
            "uint8[-5]",
            "uint8[5x]",
            "uint8[ 5]",
            "uint8[5 ]",
            "uint8[0x5]",
            "uint8[1e3]",
            "uint8[abc]",
            "uint8[5]trailing",
            "uint8[]trailing",
            "uint",
            "int",
            "uint0",
            "uint8[0]",
            "uint8[][]",
        ];
        for bad in rejected {
            assert!(AbiType::new(bad).is_err(), "expected {bad} to be rejected");
        }
    }

    // Port of vm/abi/type_fuzz_test.go
    #[test]
    fn test_new_type_empty_and_array_overflow_boundaries() {
        assert!(AbiType::new("").is_err());
        assert!(AbiType::new("uint256").is_ok());

        let overflow_size = (isize::MAX as usize) / 8 + 1;
        assert!(AbiType::new(&format!("uint64[{overflow_size}]")).is_err());
        assert!(AbiType::new("uint64[99999999999999999999999999]").is_err());
        assert!(AbiType::new("uint64[10]").is_ok());
        assert!(AbiType::new("address[5]").is_ok());

        if usize::BITS == 64 {
            assert!(AbiType::new("uint64[1152921504606846975]").is_ok()); // 2^60 - 1
            assert!(AbiType::new("uint64[1152921504606846976]").is_err()); // 2^60
        }
    }

    // Port of vm/abi/pack_guards_test.go
    #[test]
    fn test_pack_fixed_width_guards_and_empty_slice_of_arrays() {
        const PACK_GUARDS_ABI: &str = r#"[
            {"type":"function","name":"address","inputs":[{"name":"v","type":"address"},{"name":"n","type":"uint64"}]},
            {"type":"function","name":"tokenStandard","inputs":[{"name":"v","type":"tokenStandard"},{"name":"n","type":"uint64"}]},
            {"type":"function","name":"hash","inputs":[{"name":"v","type":"hash"},{"name":"n","type":"uint64"}]},
            {"type":"function","name":"bytes20","inputs":[{"name":"v","type":"bytes20"},{"name":"n","type":"uint64"}]},
            {"type":"function","name":"addresses","inputs":[{"name":"v","type":"address[]"},{"name":"n","type":"uint64"}]},
            {"type":"function","name":"addressPair","inputs":[{"name":"v","type":"address[2]"},{"name":"n","type":"uint64"}]}
        ]"#;
        let contract = AbiContract::from_json_panic(PACK_GUARDS_ABI);
        let patterned = |n: usize| -> Vec<u8> { (1..=n).map(|i| i as u8).collect() };

        let methods = [
            ("address", ADDRESS_SIZE, false),
            ("tokenStandard", ZENON_TOKEN_STANDARD_SIZE, false),
            ("hash", HASH_SIZE, false),
            ("bytes20", 20usize, true),
        ];

        let mut n_word = vec![0u8; WORD_SIZE];
        n_word[WORD_SIZE - 1] = 7;

        for (method, size, right_pad) in methods {
            // Rejected shapes.
            let bad_values = vec![
                AbiValue::Int64(7),
                AbiValue::String("a".repeat(size)),
                AbiValue::FixedBytes(patterned(size + 1)),
                AbiValue::FixedBytes(patterned(size - 1)),
                AbiValue::FixedBytes(patterned(WORD_SIZE + 1)),
                AbiValue::Bytes(patterned(size + 1)),
                AbiValue::Bytes(patterned(size - 1)),
                AbiValue::Bytes(Vec::new()),
            ];
            for bad in bad_values {
                assert!(
                    contract.pack_method(method, &[bad, 7u64.into()]).is_err(),
                    "method {method} should reject mismatched fixed-width value"
                );
            }

            // Accepted shapes.
            let mut want = vec![0u8; WORD_SIZE];
            if right_pad {
                want[..size].copy_from_slice(&patterned(size));
            } else {
                want[WORD_SIZE - size..].copy_from_slice(&patterned(size));
            }
            want.extend_from_slice(&n_word);

            for good in [
                AbiValue::FixedBytes(patterned(size)),
                AbiValue::Bytes(patterned(size)),
            ] {
                let data = contract.pack_method(method, &[good, 7u64.into()]).unwrap();
                assert_eq!(&data[4..], &want[..]);
            }
        }

        // Zenon types round-trip.
        let hash = Hash::from_hex_panic(
            "0102030405060708091011121314151617181920212223242526272829303132",
        );
        let roundtrips: Vec<(&str, AbiValue)> = vec![
            ("address", AbiValue::Address(PILLAR_CONTRACT)),
            ("tokenStandard", AbiValue::TokenStandard(QSR_TOKEN_STANDARD)),
            ("hash", AbiValue::Hash(hash)),
            (
                "addresses",
                AbiValue::Slice(vec![
                    AbiValue::Address(PILLAR_CONTRACT),
                    AbiValue::Address(TOKEN_CONTRACT),
                ]),
            ),
            ("addresses", AbiValue::Slice(vec![])),
            (
                "addressPair",
                AbiValue::Array(vec![
                    AbiValue::Address(PILLAR_CONTRACT),
                    AbiValue::Address(TOKEN_CONTRACT),
                ]),
            ),
        ];
        for (method, val) in roundtrips {
            let data = contract
                .pack_method(method, &[val.clone(), 7u64.into()])
                .unwrap();
            let unpacked = contract.unpack_method(method, &data).unwrap();
            assert_eq!(unpacked[0], val);
            assert_eq!(unpacked[1], AbiValue::Uint64(7));
            let repacked = contract.pack_method(method, &unpacked).unwrap();
            assert_eq!(repacked, data);
        }

        // Overlong elements inside slices/arrays rejected.
        let overlong = AbiValue::Bytes(patterned(ADDRESS_SIZE + 1));
        assert!(contract
            .pack_method(
                "addresses",
                &[
                    AbiValue::Slice(vec![
                        AbiValue::Bytes(patterned(ADDRESS_SIZE)),
                        overlong.clone()
                    ]),
                    7u64.into(),
                ]
            )
            .is_err());
        assert!(contract
            .pack_method(
                "addressPair",
                &[
                    AbiValue::Array(vec![overlong.clone(), overlong]),
                    7u64.into()
                ]
            )
            .is_err());

        // Empty slice of fixed arrays (synthetic nested type).
        let inner = AbiType::new("uint8[2]").unwrap();
        let slice_of_arr = AbiType {
            elem: Some(Box::new(inner)),
            size: 0,
            kind: AbiTypeKind::Slice,
            string_kind: "uint8[2][]".to_owned(),
        };
        let empty = AbiValue::Slice(vec![]);
        assert!(type_check(&slice_of_arr, &empty).is_ok());
        assert_eq!(
            pack_value(&slice_of_arr, &empty).unwrap(),
            vec![0u8; WORD_SIZE]
        );
        assert!(type_check(
            &slice_of_arr,
            &AbiValue::Slice(vec![AbiValue::Array(vec![1u8.into(), 2u8.into()])])
        )
        .is_ok());
        assert!(type_check(
            &slice_of_arr,
            &AbiValue::Slice(vec![AbiValue::Array(vec![
                1u8.into(),
                2u8.into(),
                3u8.into()
            ])])
        )
        .is_err());
    }

    // Port of vm/abi/unpack_alias_test.go
    #[test]
    fn test_unpack_aliased_dynamic_elements() {
        const ALIAS_ABI: &str = r#"[
            {"type":"function","name":"strings","inputs":[{"name":"v","type":"string[]"}]},
            {"type":"function","name":"blobs","inputs":[{"name":"v","type":"bytes[]"}]},
            {"type":"function","name":"stringsThenN","inputs":[{"name":"v","type":"string[]"},{"name":"n","type":"uint64"}]}
        ]"#;
        let contract = AbiContract::from_json_panic(ALIAS_ABI);

        let word = |n: usize| -> Vec<u8> {
            let mut b = vec![0u8; WORD_SIZE];
            b[WORD_SIZE - 8..].copy_from_slice(&(n as u64).to_be_bytes());
            b
        };
        let aliased_array = |n: usize, payload: &[u8]| -> Vec<u8> {
            let mut enc = Vec::new();
            enc.extend_from_slice(&word(WORD_SIZE));
            enc.extend_from_slice(&word(n));
            for _ in 0..n {
                enc.extend_from_slice(&word(n * WORD_SIZE));
            }
            enc.extend_from_slice(&word(payload.len()));
            let padded_len = payload.len().div_ceil(WORD_SIZE) * WORD_SIZE;
            enc.extend_from_slice(&right_pad_bytes(payload, padded_len));
            enc
        };
        let call_data = |method: &str, enc: &[u8]| -> Vec<u8> {
            let mut out = contract.method(method).unwrap().id().to_vec();
            out.extend_from_slice(enc);
            out
        };

        // 1-element fixture matches packer output byte-for-byte.
        let payload = vec![b'z'; 45];
        let packed_s = contract
            .pack_method(
                "strings",
                &[vec![String::from_utf8(payload.clone()).unwrap()].into()],
            )
            .unwrap();
        assert_eq!(packed_s, call_data("strings", &aliased_array(1, &payload)));
        let packed_b = contract
            .pack_method("blobs", &[vec![payload.clone()].into()])
            .unwrap();
        assert_eq!(packed_b, call_data("blobs", &aliased_array(1, &payload)));

        // 1000 offsets onto 32000-byte payload rejected with "alias" error.
        let big_payload = vec![b'q'; 32_000];
        for method in ["strings", "blobs"] {
            let data = call_data(method, &aliased_array(1000, &big_payload));
            let err = contract.unpack_method(method, &data).unwrap_err();
            assert!(err.to_string().contains("alias"), "unexpected err: {err}");
        }

        // Exact boundary: 2 elements of 96 bytes fill 192-byte array -> accepted; 3 -> rejected.
        let p96 = vec![b'y'; 96];
        let two = contract
            .unpack_method("strings", &call_data("strings", &aliased_array(2, &p96)))
            .unwrap();
        let s96 = "y".repeat(96);
        assert_eq!(
            two[0].clone().into_vec_string().unwrap(),
            vec![s96.clone(), s96]
        );

        let three_err = contract
            .unpack_method("strings", &call_data("strings", &aliased_array(3, &p96)))
            .unwrap_err();
        assert_eq!(
            three_err.to_string(),
            "abi: aliased dynamic elements exceed the input byte budget: 192 bytes decoded, next element 96 bytes, input 224 bytes"
        );

        // Canonical roundtrips.
        for case in [
            vec![],
            vec!["".to_owned()],
            vec![
                "a".to_owned(),
                "b".repeat(40),
                "".to_owned(),
                "c".repeat(32),
            ],
        ] {
            let data = contract
                .pack_method("strings", &[case.clone().into()])
                .unwrap();
            let out = contract.unpack_method("strings", &data).unwrap();
            assert_eq!(out[0].clone().into_vec_string().unwrap(), case);
        }

        let blobs = vec![vec![1u8], vec![2u8; 33], vec![]];
        let data = contract
            .pack_method("blobs", &[blobs.clone().into()])
            .unwrap();
        let out = contract.unpack_method("blobs", &data).unwrap();
        assert_eq!(out[0].clone().into_vec_bytes().unwrap(), blobs);

        let pair_data = contract
            .pack_method(
                "stringsThenN",
                &[vec!["x".to_owned(), "y".repeat(70)].into(), 7u64.into()],
            )
            .unwrap();
        let pair_out = contract.unpack_method("stringsThenN", &pair_data).unwrap();
        assert_eq!(
            pair_out[0].clone().into_vec_string().unwrap(),
            vec!["x".to_owned(), "y".repeat(70)]
        );
        assert_eq!(pair_out[1].clone().into_u64().unwrap(), 7);
    }

    #[test]
    fn test_address_token_hash_zero_and_capitalise() {
        assert_eq!(capitalise("__fooBar"), "FooBar");
        assert_eq!(capitalise("___"), "");
        assert_eq!(Address::ZERO.as_bytes().len(), ADDRESS_SIZE);
        assert_eq!(
            ZenonTokenStandard::ZERO.as_bytes().len(),
            ZENON_TOKEN_STANDARD_SIZE
        );
        assert_eq!(Hash::ZERO.as_bytes().len(), HASH_SIZE);
    }

    #[test]
    fn test_display_empty_var_error_all_int_widths_and_non_utf8_string() {
        // Method & Variable Display formatting
        const SAMPLE: &str = r#"[
            {"type":"function","name":"Fuse","inputs":[{"name":"address","type":"address"}]},
            {"type":"variable","name":"fusionInfo","inputs":[
                {"name":"amount","type":"uint256"},
                {"name":"expirationHeight","type":"uint64"},
                {"name":"beneficiary","type":"address"}
            ]}
        ]"#;
        let c = AbiContract::from_json(SAMPLE).unwrap();
        assert_eq!(
            c.method("Fuse").unwrap().to_string(),
            "onMessage Fuse(address address)"
        );
        assert_eq!(
            c.variable("fusionInfo").unwrap().to_string(),
            "struct fusionInfo { uint256 amount,uint64 expirationHeight,address beneficiary }"
        );

        // Empty variable inputs rejected
        let empty_var = r#"[{"type":"variable","name":"bad","inputs":[]}]"#;
        assert_eq!(
            AbiContract::from_json(empty_var).unwrap_err(),
            AbiError::InvalidEmptyVariableInput
        );

        // All signed/unsigned integer widths with negative values and dirty upper padding
        const ALL_INTS: &str = r#"[{"type":"function","name":"Ints","inputs":[
            {"name":"a","type":"int8"},
            {"name":"b","type":"int16"},
            {"name":"c","type":"int32"},
            {"name":"d","type":"int64"},
            {"name":"e","type":"uint8"},
            {"name":"f","type":"uint16"},
            {"name":"g","type":"uint32"},
            {"name":"h","type":"uint64"},
            {"name":"i","type":"int256"}
        ]}]"#;
        let ic = AbiContract::from_json(ALL_INTS).unwrap();
        let vals = vec![
            AbiValue::Int8(-42),
            AbiValue::Int16(-12_345),
            AbiValue::Int32(-1_000_000),
            AbiValue::Int64(-9_000_000_000_000),
            AbiValue::Uint8(200),
            AbiValue::Uint16(60_000),
            AbiValue::Uint32(3_000_000_000),
            AbiValue::Uint64(u64::MAX - 1),
            AbiValue::BigInt(BigInt::from(-1)),
        ];
        let mut encoded = ic.pack_method("Ints", &vals).unwrap();
        // Dirty upper padding byte of positive uint8 slot (index 4 -> byte 4 + 4*32)
        encoded[4 + 4 * WORD_SIZE] = 0xab;
        let decoded = ic.unpack_method("Ints", &encoded).unwrap();
        assert_eq!(decoded[0], AbiValue::Int8(-42));
        assert_eq!(decoded[1], AbiValue::Int16(-12_345));
        assert_eq!(decoded[2], AbiValue::Int32(-1_000_000));
        assert_eq!(decoded[3], AbiValue::Int64(-9_000_000_000_000));
        assert_eq!(decoded[4], AbiValue::Uint8(200));
        assert_eq!(decoded[5], AbiValue::Uint16(60_000));
        assert_eq!(decoded[6], AbiValue::Uint32(3_000_000_000));
        assert_eq!(decoded[7], AbiValue::Uint64(u64::MAX - 1));
        // int256(-1) unpacks UNSIGNED as 2^256 - 1!
        assert_eq!(
            decoded[8],
            AbiValue::BigInt((BigInt::from(1u8) << 256usize) - BigInt::from(1))
        );

        // Non-UTF-8 raw bytes in ABI `string` roundtrip cleanly through UnpackValues -> Pack -> CheckNoTrailingBytes
        const STR_ABI: &str =
            r#"[{"type":"function","name":"Echo","inputs":[{"name":"s","type":"string"}]}]"#;
        let sc = AbiContract::from_json(STR_ABI).unwrap();
        let raw_bytes = vec![0xffu8, 0xfe, 0x80, 0x00, 0x41];
        let call = sc
            .pack_method("Echo", &[AbiValue::RawString(raw_bytes.clone())])
            .unwrap();
        assert!(sc.check_no_trailing_bytes(&call).is_ok());
        let unpacked = sc.unpack_method("Echo", &call).unwrap();
        assert_eq!(unpacked, vec![AbiValue::RawString(raw_bytes)]);
        assert_eq!(sc.repack_method("Echo", &call).unwrap(), call);
        let mut with_trailing = call.clone();
        with_trailing.push(0x00);
        assert_eq!(
            sc.check_no_trailing_bytes(&with_trailing),
            Err(crate::constants::VmError::AbDataTrailingBytes)
        );
    }

    #[test]
    fn test_zero_arg_unpack_method_rejects_with_wrong_packed_length() {
        const ABI: &str = r#"[{"type":"function","name":"Ping","inputs":[]}]"#;
        let c = AbiContract::from_json(ABI).unwrap();
        let sel = c.pack_method("Ping", &[]).unwrap();
        assert_eq!(sel.len(), 4);

        // Exact 4-byte call: unpack_empty_method succeeds, unpack_method returns EmptyInput.
        assert!(c.unpack_empty_method("Ping", &sel).is_ok());
        assert_eq!(c.unpack_method("Ping", &sel), Err(AbiError::EmptyInput));
        assert!(c.check_no_trailing_bytes(&sel).is_ok());

        // 4-byte selector + trailing byte: unpack_method mirrors Go unpackAtomic -> WrongPackedLength(0),
        // unpack_empty_method returns InputTooLong, check_no_trailing_bytes catches AbDataTrailingBytes.
        let mut with_trailing = sel.clone();
        with_trailing.push(0x00);
        assert_eq!(
            c.unpack_method("Ping", &with_trailing),
            Err(AbiError::WrongPackedLength(0))
        );
        assert_eq!(
            c.unpack_empty_method("Ping", &with_trailing),
            Err(AbiError::InputTooLong)
        );
        assert_eq!(
            c.check_no_trailing_bytes(&with_trailing),
            Err(crate::constants::VmError::AbDataTrailingBytes)
        );
    }

    #[test]
    fn test_huge_fixed_array_pack_fails_without_overflow_or_oom() {
        let mut huge_decls = vec!["uint64[100000000000]"];
        if usize::BITS == 64 {
            huge_decls.push("uint64[1152921504606846975]"); // 2^60 - 1
        }
        for decl in huge_decls {
            let ty = AbiType::new(decl).unwrap();
            // Saturated helpers must never panic in debug mode.
            let _ = ty.type_size();
            let _ = ty.array_total_len();
            let _ = ty.full_elem_size();

            let args = Arguments::new(vec![Argument::new("arr", ty)]);
            let err = args
                .pack(&[AbiValue::Array(vec![AbiValue::Uint64(1)])])
                .unwrap_err();
            assert!(
                matches!(err, AbiError::TypeMismatch { .. }),
                "expected TypeMismatch for {decl}, got {err:?}"
            );
            // Unpacking a tiny payload against a huge fixed array fails cleanly.
            assert!(args.unpack_values(&[0u8; WORD_SIZE]).is_err());
        }
    }

    #[test]
    fn test_dynamic_bytes_rejects_fixed_width_byte_types() {
        const BYTES_ABI: &str =
            r#"[{"type":"function","name":"TakeBytes","inputs":[{"name":"b","type":"bytes"}]}]"#;
        let c = AbiContract::from_json(BYTES_ABI).unwrap();
        let bytes_ty = AbiType::new("bytes").unwrap();

        let rejected = [
            AbiValue::Address(PILLAR_CONTRACT),
            AbiValue::TokenStandard(QSR_TOKEN_STANDARD),
            AbiValue::Hash(Hash::ZERO),
            AbiValue::FixedBytes(vec![1, 2, 3, 4]),
        ];
        for val in rejected {
            assert!(
                matches!(
                    type_check(&bytes_ty, &val),
                    Err(AbiError::TypeMismatch { .. })
                ),
                "bytes should reject {val:?}"
            );
            assert!(
                matches!(
                    c.pack_method("TakeBytes", std::slice::from_ref(&val)),
                    Err(AbiError::TypeMismatch { .. })
                ),
                "pack_method(bytes) should reject {val:?}"
            );
        }

        // Dynamic AbiValue::Bytes is still accepted and round-trips.
        let payload = vec![0xde, 0xad, 0xbe, 0xef];
        let encoded = c
            .pack_method("TakeBytes", &[AbiValue::Bytes(payload.clone())])
            .unwrap();
        let decoded = c.unpack_method("TakeBytes", &encoded).unwrap();
        assert_eq!(decoded, vec![AbiValue::Bytes(payload)]);
    }

    #[test]
    fn test_from_json_validates_outputs_and_accepts_go_null_omitted_fields() {
        // Top-level null -> empty contract (Go json.Unmarshal into slice).
        let empty = AbiContract::from_json("null").unwrap();
        assert!(empty.methods.is_empty());
        assert!(empty.variables.is_empty());

        // Nullable/omitted fields and null array elements accepted cleanly.
        let lenient = r#"[
            null,
            {"type": null, "name": null, "inputs": null, "outputs": null},
            {"type": "function", "name": "NoInputs"},
            {"type": "function", "name": "NullInputs", "inputs": null, "outputs": null},
            {"type": "function", "name": "WithOutput", "inputs": [{"type": "uint64", "name": null, "indexed": null}], "outputs": [{"type": "bool"}]}
        ]"#;
        let c = AbiContract::from_json(lenient).unwrap();
        assert!(c.method("NoInputs").unwrap().inputs.is_empty());
        assert!(c.method("NullInputs").unwrap().inputs.is_empty());
        let with_out = c.method("WithOutput").unwrap();
        assert_eq!(with_out.inputs.len(), 1);
        assert_eq!(with_out.inputs.as_slice()[0].name, "");
        assert!(!with_out.inputs.as_slice()[0].indexed);

        // Malformed output type rejected (even on unknown/event entry, matching Go json.Unmarshal).
        let bad_output = r#"[
            {"type": "function", "name": "F", "inputs": [], "outputs": [{"name": "r", "type": "uint0"}]}
        ]"#;
        assert_eq!(
            AbiContract::from_json(bad_output).unwrap_err(),
            AbiError::InvalidZeroVariableSize
        );

        let bad_event_output = r#"[
            {"type": "event", "name": "E", "outputs": [{"name": "r", "type": "notAType"}]}
        ]"#;
        assert!(matches!(
            AbiContract::from_json(bad_event_output).unwrap_err(),
            AbiError::UnsupportedArgType(_)
        ));

        // Omitted or null argument `type` reaches AbiType::new("") -> InvalidAbiType("").
        let omitted_arg_type = r#"[{"type": "function", "name": "F", "inputs": [{"name": "x"}]}]"#;
        assert_eq!(
            AbiContract::from_json(omitted_arg_type).unwrap_err(),
            AbiError::InvalidAbiType(String::new())
        );

        let null_arg_type =
            r#"[{"type": "function", "name": "F", "inputs": [{"name": "x", "type": null}]}]"#;
        assert_eq!(
            AbiContract::from_json(null_arg_type).unwrap_err(),
            AbiError::InvalidAbiType(String::new())
        );

        // Null argument entry inside inputs array -> zero RawArgument -> InvalidAbiType("").
        let null_arg_item = r#"[{"type": "function", "name": "F", "inputs": [null]}]"#;
        assert_eq!(
            AbiContract::from_json(null_arg_item).unwrap_err(),
            AbiError::InvalidAbiType(String::new())
        );
    }
}
