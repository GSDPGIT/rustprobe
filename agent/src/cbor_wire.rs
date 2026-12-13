//! Pure-Rust RFC 8949 Self-Described CBOR wire codec (`0xD9, 0xD9, 0xF7` tag 55799)
//! with compact integer-interned map keys (`CBOR_KEY_DICT`) for WebSocket binary frames.

use anyhow::Result;
use serde_json::Value;
pub use wire_codec::{encode, encode_into};

/// Decode a Hub command with the Agent's stricter container rules.
pub fn decode(bytes: &[u8]) -> Result<Value> {
    wire_codec::decode(bytes, wire_codec::Receiver::Agent)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use wire_codec::{CBOR_KEY_DICT, SELF_DESCRIBED_CBOR_PREFIX};

    #[test]
    fn agent_keeps_numeric_method_and_byte_array() -> Result<()> {
        let frame = [0xa2, 1, 3, 2, 0x42, 0xff, 0x00];
        assert_eq!(decode(&frame)?, json!({"method": 3, "params": [255, 0]}));
        Ok(())
    }

    #[test]
    fn dictionary_matches_contract_v5_exact_indices() {
        assert_eq!(CBOR_KEY_DICT.len(), 48);
        assert_eq!(CBOR_KEY_DICT[0], "jsonrpc");
        assert_eq!(CBOR_KEY_DICT[1], "method");
        assert_eq!(CBOR_KEY_DICT[2], "params");
        assert_eq!(CBOR_KEY_DICT[3], "report");
        assert_eq!(CBOR_KEY_DICT[7], "boot_id");
        assert_eq!(CBOR_KEY_DICT[41], "pve");
        assert_eq!(CBOR_KEY_DICT[42], "ssh_failed");
        assert_eq!(CBOR_KEY_DICT[43], "ssh_alert_ip");
        assert_eq!(CBOR_KEY_DICT[44], "ups");
        assert_eq!(CBOR_KEY_DICT[45], "zfs");
        assert_eq!(CBOR_KEY_DICT[46], "task_id");
        assert_eq!(CBOR_KEY_DICT[47], "latency");
    }

    #[test]
    fn self_described_cbor_roundtrips_rpc_report_and_compresses_keys() {
        let payload = json!({
            "method": "report",
            "params": {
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
            }
        });

        let json_bytes = serde_json::to_vec(&payload).unwrap();
        let cbor_bytes = encode(&payload).unwrap();
        assert!(cbor_bytes.starts_with(&SELF_DESCRIBED_CBOR_PREFIX));
        assert!(
            cbor_bytes.len() < json_bytes.len(),
            "CBOR ({} B) should be more compact than JSON ({} B)",
            cbor_bytes.len(),
            json_bytes.len()
        );

        let decoded = decode(&cbor_bytes).unwrap();
        assert_eq!(decoded, payload);
        // Also verify decoding without the 3-byte self-described tag prefix works.
        assert_eq!(decode(&cbor_bytes[3..]).unwrap(), payload);
    }

    #[test]
    fn decoder_accepts_plain_string_keys_f16_f32_byte_strings_and_rejects_malformed() {
        // Map with 1 plain text key `"cpu"` -> f16 `1.5`, and 1 interned key `28` ("tcp") -> f32 `2.5`.
        let valid_mixed = [
            0xD9, 0xD9, 0xF7, 0xA2, 0x63, b'c', b'p', b'u', 0xF9, 0x3E, 0x00, 0x18, 28, 0xFA, 0x40, 0x20,
            0x00, 0x00,
        ];
        let v = decode(&valid_mixed).unwrap();
        assert_eq!(v["cpu"], 1.5);
        assert_eq!(v["tcp"], 2.5);

        // Byte string (major 2) decodes to JSON byte array.
        let bstr = [0x43, 10, 20, 30];
        assert_eq!(decode(&bstr).unwrap(), json!([10, 20, 30]));

        // Reject empty, truncated, trailing garbage, out-of-range key index, and OOM claims.
        assert!(decode(&[]).is_err());
        assert!(decode(&SELF_DESCRIBED_CBOR_PREFIX).is_err());
        assert!(decode(&[0x01, 0x02]).is_err(), "trailing bytes rejected");
        assert!(decode(&[0xA1, 0x18, 99, 0x01]).is_err(), "out-of-bounds key index rejected");
        assert!(
            decode(&[0x9B, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_err(),
            "oversized array claim rejected without OOM"
        );
        assert!(decode(&[0xF9, 0x7E, 0x00]).is_err(), "NaN f16 rejected");
    }
}
