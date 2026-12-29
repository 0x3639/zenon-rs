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
pub use go_string::{go_utf8_lossy, GoString};
pub use method::Method;
pub use numbers::{left_pad_bytes, padded_big_bytes, right_pad_bytes, u256, WORD_SIZE};
pub use pack::{pack_value, type_check};
pub use type_def::{AbiType, AbiTypeKind};
pub(crate) use unpack::peek_payload;
pub use unpack::to_abi_value;
pub use value::{AbiValue, FromAbiValue, ToAbiValue};
pub use variable::Variable;
pub use zenon_common::letter_case::to_lower as go_strings_to_lower;

#[cfg(test)]
mod tests {
    use zenon_common::math::{I512, U256, U512};
    use zenon_common::types::{
        Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE, PILLAR_CONTRACT,
        QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZENON_TOKEN_STANDARD_SIZE,
    };
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use super::unpack::read_fixed_bytes;
    use super::*;

    fn expected_u256(n: I512) -> [u8; WORD_SIZE] {
        let (_, rem) = n
            .euclidean_div_rem(I512::from_uint(U512::P256))
            .expect("non-zero 2^256 modulus");
        rem.try_narrow::<4>()
            .expect("remainder < 2^256")
            .to_be_bytes_32()
    }

    fn u256_cases() -> Vec<I512> {
        let two256 = I512::from_uint(U512::P256);
        let one = I512::ONE;
        vec![
            I512::ZERO,
            I512::from_u64(5),
            two256.checked_sub(one).unwrap(),
            two256,
            two256.checked_add(I512::from_u64(7)).unwrap(),
            I512::from_i64(-1),
            I512::from_i64(-2),
            two256.negate(),
            two256.checked_add(one).unwrap().negate(),
            // 12 * (2^255 - 1) = 259-bit LiquidityStake weighted amount
            I512::from_uint(
                U512::from_u64(12)
                    .checked_mul(U256::P255_M1.widen::<8>())
                    .unwrap(),
            ),
        ]
    }

    // Port of vm/abi/error_test.go::TestErrorMessagesRenderSaneValues
    #[test]
    fn test_error_messages_render_sane_values() {
        let err1 = AbiError::ElementOffsetOutOfBounds {
            index: 2,
            offset: 32 + WORD_SIZE * 2,
            output_len: 8,
        };
        assert_eq!(
            err1.to_string(),
            "abi: dynamic element 2 offset 96 out of bounds (8)"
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
        let contract = AbiContract::from_json(PACK_BOUNDS_ABI).unwrap();
        for n in u256_cases() {
            let want = expected_u256(n);
            let before = n.to_string();
            let got = u256(n);
            assert_eq!(got, want);
            assert_eq!(n.to_string(), before);

            let method_data = contract
                .pack_method("take", &[AbiValue::BigInt(n)])
                .unwrap();
            assert_eq!(&method_data[4..], &want[..]);

            let var_data = contract
                .pack_variable("held", &[AbiValue::BigInt(n)])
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
        let contract = AbiContract::from_json(PACK_GUARDS_ABI).unwrap();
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
        let contract = AbiContract::from_json(ALIAS_ABI).unwrap();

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
            "abi: unpacking arg 0 (string[]): abi: aliased dynamic elements exceed the input byte budget"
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
            AbiValue::BigInt(I512::from_i64(-1)),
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
        assert_eq!(decoded[8], AbiValue::from(U256::MAX));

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
    fn test_zero_arg_method_is_only_read_by_unpack_empty_method() {
        const ABI: &str = r#"[{"type":"function","name":"Ping","inputs":[]}]"#;
        let c = AbiContract::from_json(ABI).unwrap();
        let sel = c.pack_method("Ping", &[]).unwrap();
        assert_eq!(sel.len(), 4);

        // The argument count is checked before the length, so both calls name the method.
        assert!(c.unpack_empty_method("Ping", &sel).is_ok());
        let no_inputs = || Err(AbiError::MethodHasNoInputs("Ping".to_owned()));
        assert_eq!(c.unpack_method("Ping", &sel), no_inputs());
        assert!(c.check_no_trailing_bytes(&sel).is_ok());

        // Selector + trailing byte: unpack_empty_method wants exactly 4 bytes and
        // check_no_trailing_bytes catches AbDataTrailingBytes.
        let mut with_trailing = sel.clone();
        with_trailing.push(0x00);
        assert_eq!(c.unpack_method("Ping", &with_trailing), no_inputs());
        assert_eq!(
            c.unpack_empty_method("Ping", &with_trailing),
            Err(AbiError::EmptyMethodDataLength {
                name: "Ping".to_owned(),
                len: 5
            })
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

    // === Phase 0 zenon-testkit shrinking property tests (docs/BUG_CATALOG.md) ===

    #[test]
    fn prop_u256_wrap_and_int256_unsigned_unpack_roundtrip() {
        const INT_ABI: &str = r#"[
            {"type":"function","name":"f","inputs":[{"name":"a","type":"int256"},{"name":"b","type":"uint256"}]}
        ]"#;
        let contract = AbiContract::from_json(INT_ABI).unwrap();

        check_prop("prop_u256_wrap_and_int256_unsigned_unpack", |g| {
            let neg = g.bool();
            let lo = g.u64();
            let hi = g.u64();
            let high_limb = g.u64() & 0xff; // up to 320-bit (> 2^256!)
            let mag = U512::from_limbs([lo, hi, g.u64(), g.u64(), high_limb, 0, 0, 0]);
            let a = I512::from_parts(neg, mag);
            let b = I512::from_uint(
                U512::from_u64(12)
                    .checked_mul(
                        U256::from_limbs([g.u64(), g.u64(), g.u64(), g.u64() & (i64::MAX as u64)])
                            .widen::<8>(),
                    )
                    .unwrap(),
            );

            let want_a = expected_u256(a);
            let want_b = expected_u256(b);
            prop_assert_eq!(u256(a), want_a);
            prop_assert_eq!(u256(b), want_b);

            let encoded = contract
                .pack_method("f", &[AbiValue::BigInt(a), AbiValue::BigInt(b)])
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(&encoded[4..36], &want_a[..]);
            prop_assert_eq!(&encoded[36..68], &want_b[..]);

            // Both int256 and uint256 unpack UNSIGNED to the exact mod-2^256 value.
            let unpacked = contract
                .unpack_method("f", &encoded)
                .map_err(|e| e.to_string())?;
            let exp_a = AbiValue::from(U256::from_be_bytes_32(want_a));
            let exp_b = AbiValue::from(U256::from_be_bytes_32(want_b));
            prop_assert_eq!(unpacked[0].clone(), exp_a);
            prop_assert_eq!(unpacked[1].clone(), exp_b);

            // Re-packing unpacked values is byte-for-byte identical.
            let repacked = contract
                .pack_method("f", &unpacked)
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(repacked, encoded);
            Ok(())
        });
    }

    #[test]
    fn prop_abi_bool_strict_padding_vs_dirty_scalar_padding() {
        const PAD_ABI: &str = r#"[
            {"type":"function","name":"scalars","inputs":[
                {"name":"u","type":"uint64"},
                {"name":"i","type":"int32"},
                {"name":"a","type":"address"},
                {"name":"z","type":"tokenStandard"}
            ]},
            {"type":"function","name":"flag","inputs":[{"name":"b","type":"bool"}]}
        ]"#;
        let contract = AbiContract::from_json(PAD_ABI).unwrap();

        check_prop("prop_abi_bool_vs_scalar_padding", |g| {
            let u = g.boundary_u64();
            let i = g.boundary_i64() as i32;
            let addr = Address(g.fixed_bytes::<ADDRESS_SIZE>());
            let zts = ZenonTokenStandard(g.fixed_bytes::<ZENON_TOKEN_STANDARD_SIZE>());
            let mut enc = contract
                .pack_method("scalars", &[u.into(), i.into(), addr.into(), zts.into()])
                .map_err(|e| e.to_string())?;

            // Dirty padding byte in uint64, int32, address, and tokenStandard MUST be ignored on
            // unpack, while is_canonical_method_call detects the non-zero padding!
            let dirty = g.u8() | 1; // guaranteed non-zero
            enc[4 + g.range_usize(0..=23)] = dirty; // uint64 padding
            enc[4 + WORD_SIZE + g.range_usize(0..=27)] = dirty; // int32 padding
            enc[4 + 2 * WORD_SIZE + g.range_usize(0..=11)] = dirty; // address padding
            enc[4 + 3 * WORD_SIZE + g.range_usize(0..=21)] = dirty; // zts padding

            let dec = contract
                .unpack_method("scalars", &enc)
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(dec[0].clone(), AbiValue::Uint64(u));
            prop_assert_eq!(dec[1].clone(), AbiValue::Int32(i));
            prop_assert_eq!(dec[2].clone(), AbiValue::Address(addr));
            prop_assert_eq!(dec[3].clone(), AbiValue::TokenStandard(zts));
            prop_assert!(!contract.is_canonical_method_call("scalars", &enc).unwrap());
            prop_assert!(contract.check_no_trailing_bytes(&enc).is_ok());

            // Bool strictly rejects ANY non-zero byte in [0..31] OR byte[31] >= 2!
            let bad_bool = || {
                Err(AbiError::Argument {
                    index: 0,
                    ty: "bool".to_owned(),
                    source: Box::new(AbiError::BadBool),
                })
            };
            let bval = g.bool();
            let mut benc = contract
                .pack_method("flag", &[bval.into()])
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(
                contract.unpack_method("flag", &benc),
                Ok(vec![AbiValue::Bool(bval)])
            );
            let bad_idx = g.range_usize(0..=30);
            benc[4 + bad_idx] = dirty;
            prop_assert_eq!(contract.unpack_method("flag", &benc), bad_bool());

            let mut benc2 = contract
                .pack_method("flag", &[false.into()])
                .map_err(|e| e.to_string())?;
            benc2[4 + 31] = g.range_u64(2..=255) as u8;
            prop_assert_eq!(contract.unpack_method("flag", &benc2), bad_bool());
            Ok(())
        });
    }

    #[test]
    fn prop_abi_inline_fixed_array_of_dynamic_elements() {
        const ARR_ABI: &str = r#"[
            {"type":"function","name":"pair","inputs":[
                {"name":"ss","type":"string[2]"},
                {"name":"tail","type":"uint64"}
            ]},
            {"type":"function","name":"solo","inputs":[{"name":"ss","type":"string[2]"}]}
        ]"#;
        let contract = AbiContract::from_json(ARR_ABI).unwrap();

        check_prop("prop_abi_inline_fixed_array", |g| {
            let s0 = g.ascii_string(0..=40);
            let s1 = g.ascii_string(0..=40);
            let tail = g.boundary_u64();
            let arr = AbiValue::Array(vec![AbiValue::String(s0.clone()), AbiValue::String(s1)]);

            // Sole argument: inline encoding round-trips exactly.
            let solo = contract
                .pack_method("solo", std::slice::from_ref(&arr))
                .map_err(|e| e.to_string())?;
            // Zenon quirk: `string[2]` encodes INLINE (no outer offset word!), so the first word
            // after the 4-byte selector is the element-0 relative offset `64` (`2 * WORD_SIZE`).
            prop_assert_eq!(
                U256::from_be_slice(&solo[4..36]).unwrap(),
                U256::from_u64(64)
            );
            let decoded = contract
                .unpack_method("solo", &solo)
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(decoded, vec![arr.clone()]);

            // Trailing argument: Go `Arguments.Unpack` advances `virtualArgs += Size - 1` (one
            // word per element), so `tail` is read from word index 2 of the inline array body,
            // i.e. the length word of `s0`, NOT from the packed `tail` slot (Go-faithful quirk).
            let args = vec![arr.clone(), AbiValue::Uint64(tail)];
            let encoded = contract
                .pack_method("pair", &args)
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(&encoded[4..solo.len()], &solo[4..]);
            prop_assert_eq!(
                U256::from_be_slice(&encoded[solo.len()..]).unwrap(),
                U256::from_u64(tail)
            );
            let decoded = contract
                .unpack_method("pair", &encoded)
                .map_err(|e| e.to_string())?;
            prop_assert_eq!(decoded, vec![arr, AbiValue::Uint64(s0.len() as u64)]);
            Ok(())
        });
    }

    #[test]
    fn prop_abi_aliased_dynamic_array_budget_guard() {
        const ALIAS_ABI: &str =
            r#"[{"type":"function","name":"blobs","inputs":[{"name":"v","type":"bytes[]"}]}]"#;
        let contract = AbiContract::from_json(ALIAS_ABI).unwrap();

        check_prop("prop_abi_aliased_dynamic_array_budget", |g| {
            let n = g.range_usize(1..=16);
            let payload_len = g.range_usize(0..=128);
            let payload = vec![0x5a_u8; payload_len];
            let padded_len = payload_len.div_ceil(WORD_SIZE) * WORD_SIZE;

            let word = |v: usize| -> [u8; WORD_SIZE] { u256(I512::from_u64(v as u64)) };
            let mut body = Vec::new();
            body.extend_from_slice(&word(WORD_SIZE)); // outer offset -> slice len at byte 32
            body.extend_from_slice(&word(n)); // slice len = n
            for _ in 0..n {
                body.extend_from_slice(&word(n * WORD_SIZE)); // every element aliases same payload
            }
            body.extend_from_slice(&word(payload_len));
            body.extend_from_slice(&right_pad_bytes(&payload, padded_len));

            let slice_view_len = n * WORD_SIZE + WORD_SIZE + padded_len;
            let mut call = contract.method("blobs").unwrap().id().to_vec();
            call.extend_from_slice(&body);

            let res = contract.unpack_method("blobs", &call);
            if n * payload_len <= slice_view_len {
                let vals =
                    res.map_err(|e| format!("expected ok for n={n}, len={payload_len}: {e}"))?;
                let items = vals[0].clone().into_vec_bytes().unwrap();
                prop_assert_eq!(items.len(), n);
                prop_assert!(items.iter().all(|b| b.len() == payload_len));
            } else {
                prop_assert_eq!(
                    res,
                    Err(AbiError::Argument {
                        index: 0,
                        ty: "bytes[]".to_owned(),
                        source: Box::new(AbiError::AliasedDynamicElements),
                    })
                );
            }
            Ok(())
        });
    }

    #[test]
    fn prop_abi_pr339_repack_and_trailing_bytes() {
        const ABI: &str = r#"[
            {"type":"function","name":"ping","inputs":[]},
            {"type":"function","name":"send","inputs":[
                {"name":"to","type":"address"},
                {"name":"note","type":"string"}
            ]}
        ]"#;
        let contract = AbiContract::from_json(ABI).unwrap();

        check_prop("prop_abi_pr339_trailing_bytes", |g| {
            let addr = Address(g.fixed_bytes::<ADDRESS_SIZE>());
            let note = g.bytes(0..=48);
            let trail = g.bytes(1..=32);

            let canonical = contract
                .pack_method("send", &[addr.into(), AbiValue::RawString(note)])
                .map_err(|e| e.to_string())?;
            prop_assert!(contract.check_no_trailing_bytes(&canonical).is_ok());
            prop_assert!(contract
                .is_canonical_method_call("send", &canonical)
                .unwrap());

            let mut with_trail = canonical.clone();
            with_trail.extend_from_slice(&trail);
            prop_assert_eq!(
                contract.check_no_trailing_bytes(&with_trail),
                Err(crate::constants::VmError::AbDataTrailingBytes)
            );
            prop_assert_eq!(
                contract.repack_method("send", &with_trail).unwrap(),
                canonical
            );

            // Zero-arg method: 4-byte selector passes; any trailing bytes trigger AbDataTrailingBytes.
            let mut ping = contract.pack_method("ping", &[]).unwrap();
            prop_assert!(contract.check_no_trailing_bytes(&ping).is_ok());
            ping.extend_from_slice(&trail);
            prop_assert_eq!(
                contract.check_no_trailing_bytes(&ping),
                Err(crate::constants::VmError::AbDataTrailingBytes)
            );
            Ok(())
        });
    }

    #[test]
    fn prop_abi_fixed_bytes_and_array_size_bounds() {
        check_prop("prop_abi_fixed_bytes_and_array_bounds", |g| {
            let w = g.range_usize(1..=64);
            let decl = format!("bytes{w}");
            let res = AbiType::new(&decl);
            if w <= WORD_SIZE {
                let ty = res.map_err(|e| e.to_string())?;
                prop_assert_eq!(ty.kind, AbiTypeKind::FixedBytes);
                prop_assert_eq!(ty.size, w);
                let payload = g.bytes(w..=w);
                let packed = pack_value(&ty, &AbiValue::FixedBytes(payload.clone()))
                    .map_err(|e| e.to_string())?;
                prop_assert_eq!(packed.len(), WORD_SIZE);
                prop_assert_eq!(
                    to_abi_value(0, &ty, &packed),
                    Ok(AbiValue::FixedBytes(payload))
                );
                // Shorter word triggers FixedBytesInputShort (distinct from FixedBytesTooWide!).
                prop_assert_eq!(
                    read_fixed_bytes(&ty, &packed[..w - 1]),
                    Err(AbiError::FixedBytesInputShort)
                );
            } else {
                prop_assert_eq!(res, Err(AbiError::FixedBytesTooWide));
            }
            Ok(())
        });
    }

    #[test]
    fn prop_abi_malformed_unpack_never_panics() {
        const MIX_ABI: &str = r#"[
            {"type":"function","name":"mix","inputs":[
                {"name":"s","type":"string"},
                {"name":"bs","type":"bytes[]"},
                {"name":"b","type":"bool"},
                {"name":"x","type":"uint256"}
            ]}
        ]"#;
        let contract = AbiContract::from_json(MIX_ABI).unwrap();
        let sel = *contract.method("mix").unwrap().id();

        check_prop("prop_abi_malformed_unpack_no_panic", |g| {
            let mut raw = Vec::with_capacity(4 + 128);
            if g.bool() {
                raw.extend_from_slice(&sel);
            }
            raw.extend_from_slice(&g.bytes(0..=160));
            let _ = contract.unpack_method("mix", &raw);
            let _ = contract.check_no_trailing_bytes(&raw);
            let _ = contract.repack_method("mix", &raw);
            let s = g.ascii_string(0..=32);
            let _ = AbiType::new(&s);
            Ok(())
        });
    }

    #[test]
    fn peek_payload_is_none_where_the_data_ends_too_early() {
        let mut data = vec![0; 2 * WORD_SIZE];
        data[WORD_SIZE - 1] = WORD_SIZE as u8;
        data[2 * WORD_SIZE - 1] = 3;
        data.extend_from_slice(b"abc");
        for len in 0..data.len() {
            assert_eq!(peek_payload(0, &data[..len]), None, "{len} bytes");
        }
        assert_eq!(peek_payload(0, &data), Some(&b"abc"[..]));
        for index in [data.len() - WORD_SIZE + 1, data.len(), usize::MAX] {
            assert_eq!(peek_payload(index, &data), None, "word at {index}");
        }
    }
}
