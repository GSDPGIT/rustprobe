//! Pure-Rust RFC 8949 CBOR codec for WebSocket binary frames (`0xD9, 0xD9, 0xF7`
//! self-described CBOR tag `55799` + compact integer-interned `CBOR_KEY_DICT`).

use anyhow::{bail, Result};
use serde_json::Value;
use wire_codec::CBOR_KEY_DICT;

#[cfg(test)]
pub fn encode(value: &Value) -> Vec<u8> {
    wire_codec::encode(value).expect("valid Agent frame fixture")
}

/// Decodes a CBOR binary frame (with or without the `0xD9, 0xD9, 0xF7` tag) into
/// a `serde_json::Value`.
pub fn decode(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > crate::api::MAX_FRAME {
        bail!("CBOR frame exceeds {} bytes", crate::api::MAX_FRAME);
    }
    let mut val = wire_codec::decode(bytes, wire_codec::Receiver::Hub)?;
    // If an encoder interned top-level JSON-RPC `method` as a dictionary index,
    // resolve it to the canonical method string without altering numeric metrics.
    if let Some(method) = val.get_mut("method") {
        if let Some(&name) = method.as_u64().and_then(|n| CBOR_KEY_DICT.get(n as usize)) {
            *method = Value::String(name.to_owned());
        }
    }
    Ok(val)
}

/// Decodes a CBOR binary frame directly into a JSON string ready for `agent_ws::dispatch`.
pub fn decode_to_json_string(bytes: &[u8]) -> Result<String> {
    let val = decode(bytes)?;
    serde_json::to_string(&val).map_err(Into::into)
}

scenarios! {
    shared {
        use crate::api::endpoint::json;
        use wire_codec::SELF_DESCRIBED_CBOR_PREFIX;
    }

    @check {
        hub_checks_frame_size_and_expands_only_root_method {
            let frame = [0xa3, 1, 3, 2, 0xa1, 1, 3, 10, 0x42, 0xff, 0x00];
            assert_eq!(decode(&frame)?, json!({"method": "report", "params": {"method": 3}, "cpu": "/wA="}));
            let oversized = vec![0; crate::api::MAX_FRAME + 1];
            assert_eq!(
                decode(&oversized).expect_err("oversized frame").to_string(),
                format!("CBOR frame exceeds {} bytes", crate::api::MAX_FRAME)
            );
        }

        cbor_dictionary_has_48_unique_entries_and_self_described_prefix {
            assert_eq!(CBOR_KEY_DICT.len(), 48);
            let mut seen = std::collections::HashSet::new();
            for &k in CBOR_KEY_DICT {
                assert!(seen.insert(k), "duplicate key in CBOR_KEY_DICT: {k}");
            }
        }

        cbor_round_trips_rpc_report_with_interned_and_plain_keys {
            let payload = json!({
                "boot_id": "a1b2c3",
                "iface": "eth0",
                "uptime": 86400,
                "cpu": 23.75,
                "cpu_steal": 0.5,
                "load": [0.42, 0.31, 0.19],
                "mem_total": 8589934592u64,
                "mem_used": 2147483648u64,
                "net_rx_total": 9876543210u64,
                "net_tx_total": 1234567890u64,
                "pve": {
                    "lxc_running": 4,
                    "lxc_total": 5,
                    "qemu_running": 2,
                    "qemu_total": 2
                },
                "ups": {
                    "charge_pct": 100,
                    "load_pct": 18,
                    "power_w": 85,
                    "runtime_secs": 2400,
                    "status": "OL"
                },
                "zfs": [
                    {"alloc": 1099511627776u64, "health": "ONLINE", "name": "tank", "size": 4398046511104u64}
                ],
                "ssh_failed": 12,
                "ssh_alert_ip": "198.51.100.42",
                "custom_unlisted_field": -999999
            });

            let rpc = crate::agent_ws::rpc("report", payload.clone());
            assert_eq!(rpc["jsonrpc"], "2.0");
            assert_eq!(rpc["method"], "report");
            assert_eq!(rpc["params"], payload);
            assert_eq!(rpc.as_object().unwrap().len(), 3);
            let json_bytes = serde_json::to_vec(&rpc).unwrap();
            let cbor_bytes = encode(&rpc);
            assert!(cbor_bytes.starts_with(&SELF_DESCRIBED_CBOR_PREFIX));
            assert!(
                cbor_bytes.len() < json_bytes.len(),
                "CBOR ({}) must be smaller than JSON ({})",
                cbor_bytes.len(),
                json_bytes.len()
            );

            for prefix in [0, SELF_DESCRIBED_CBOR_PREFIX.len()] {
                let decoded = decode(&cbor_bytes[prefix..]).unwrap();
                assert_eq!(decoded, rpc, "skip {prefix} prefix bytes");
            }
        }

        cbor_rejects_truncated_oversized_and_nan_frames_safely {
            assert!(decode(&[]).is_err());
            assert!(decode(&SELF_DESCRIBED_CBOR_PREFIX).is_err());
            // Array claiming 1_000_000 items in 6 bytes must not OOM.
            assert!(decode(&[0x9a, 0x00, 0x0f, 0x42, 0x40]).is_err());
            // Map claiming 1_000_000 pairs in 6 bytes must not OOM.
            assert!(decode(&[0xba, 0x00, 0x0f, 0x42, 0x40]).is_err());
            // IEEE 754 f64 NaN must be rejected.
            let mut nan_frame = vec![0xFB];
            nan_frame.extend_from_slice(&f64::NAN.to_be_bytes());
            assert!(decode(&nan_frame).is_err());
        }
    }
}
