//! Pure-Rust RFC 8949 Self-Described CBOR wire codec (`0xD9, 0xD9, 0xF7` tag 55799)
//! with compact integer-interned map keys (`CBOR_KEY_DICT`) for WebSocket binary frames.

pub use wire_codec::{encode, encode_into};

/// Decode a Hub command with the Agent's stricter container rules.
pub(crate) fn decode(bytes: &[u8]) -> anyhow::Result<serde_json::Value> {
    wire_codec::decode(bytes, wire_codec::Receiver::Agent)
}

scenarios! {
    #[allow(clippy::expect_used)]
    shared {
        use serde_json::json;
        use wire_codec::{CBOR_KEY_DICT, SELF_DESCRIBED_CBOR_PREFIX};
    }

    @check {
        agent_keeps_numeric_method_and_byte_array {
            let frame = [0xa2, 1, 3, 2, 0x42, 0xff, 0x00];
            let actual = decode(&frame).expect("valid numeric method");
            assert_eq!(actual, json!({"method": 3, "params": [255, 0]}));
        }

        dictionary_matches_contract_v5_exact_indices {
            assert_eq!(CBOR_KEY_DICT.len(), 48);
            for (index, field) in [
                (0, "jsonrpc"),
                (1, "method"),
                (2, "params"),
                (3, "report"),
                (7, "boot_id"),
                (41, "pve"),
                (42, "ssh_failed"),
                (43, "ssh_alert_ip"),
                (44, "ups"),
                (45, "zfs"),
                (46, "task_id"),
                (47, "latency"),
            ] {
                assert_eq!(CBOR_KEY_DICT[index], field, "key {index}");
            }
        }

        self_described_cbor_roundtrips_rpc_report_and_compresses_keys {
            let params = json!({
                "boot_id": "abc-123/deadbeef",
                "iface": "eth0",
                "uptime": 86400_u64,
                "cpu": 12.34,
                "load": [0.42, 0.31, 0.19],
                "mem_total": 8589934592_u64,
                "mem_used": 2147483648_u64,
                "tcp": 42,
                "udp": 7,
                "procs": 128,
                "pve": {
                    "lxc_running": 4,
                    "lxc_total": 5,
                    "qemu_running": 2,
                    "qemu_total": 2
                },
                "ssh_failed": 19,
                "ups": {
                    "charge_pct": 100,
                    "load_pct": 18,
                    "power_w": 85,
                    "runtime_secs": 2400,
                    "status": "OL"
                },
                "zfs": [
                    {
                        "alloc": 1099511627776_u64,
                        "health": "ONLINE",
                        "name": "tank",
                        "size": 4398046511104_u64
                    }
                ],
                "custom_extension_key": "preserved-as-utf8",
                "neg_latency": -1,
                "neg_edge": i64::MIN,
                "u64_edge": u64::MAX,
                "flag_true": true,
                "flag_false": false,
                "empty_val": null
            });
            let envelope = crate::sticky::RpcEnvelope { method: "report", params };
            let payload = serde_json::to_value(envelope).expect("report fixture");

            let json_bytes = serde_json::to_vec(&payload).expect("valid codec fixture");
            let cbor_bytes = encode(&payload).expect("valid codec fixture");
            assert!(cbor_bytes.starts_with(&SELF_DESCRIBED_CBOR_PREFIX));
            assert!(
                cbor_bytes.len() < json_bytes.len(),
                "CBOR ({} B) should be more compact than JSON ({} B)",
                cbor_bytes.len(),
                json_bytes.len()
            );

            for wire in [&cbor_bytes[..], &cbor_bytes[3..]] {
                assert_eq!(decode(wire).expect("tagged or untagged report"), payload);
            }
        }

        decoder_accepts_plain_string_keys_f16_f32_byte_strings_and_rejects_malformed {
            // Map with 1 plain text key `"cpu"` -> f16 `1.5`, and 1 interned key `28` ("tcp") -> f32 `2.5`.
            let valid_mixed = [
                0xD9, 0xD9, 0xF7, 0xA2, 0x63, b'c', b'p', b'u', 0xF9, 0x3E, 0x00, 0x18, 28, 0xFA, 0x40, 0x20,
                0x00, 0x00,
            ];
            let v = decode(&valid_mixed).expect("valid codec fixture");
            assert_eq!(v["cpu"], 1.5);
            assert_eq!(v["tcp"], 2.5);

            // Byte string (major 2) decodes to JSON byte array.
            let bstr = [0x43, 10, 20, 30];
            assert_eq!(decode(&bstr).expect("valid codec fixture"), json!([10, 20, 30]));

            // Reject empty, truncated, trailing garbage, out-of-range key index, and OOM claims.
            for invalid in [
                &[][..],
                &SELF_DESCRIBED_CBOR_PREFIX,
                &[0x01, 0x02],
                &[0xA1, 0x18, 99, 0x01],
                &[0x9B, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                &[0xF9, 0x7E, 0x00], // NaN f16
            ] {
                assert!(decode(invalid).is_err(), "invalid CBOR {invalid:x?}");
            }
        }
    }
}
