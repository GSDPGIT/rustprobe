//! Shared monitoring frame format with endpoint-specific reader policies.
use anyhow::{bail, Result};
use serde_json::Value;

mod decode;
pub mod telemetry;

pub use decode::{decode, Receiver};

/// Standard RFC 8949 Self-Described CBOR Tag `55799` (`0xd9f7`) 3-byte prefix.
pub const SELF_DESCRIBED_CBOR_PREFIX: [u8; 3] = [0xD9, 0xD9, 0xF7];

/// Outbound Agent nesting budget. The two receivers have separate limits.
pub const MAX_DEPTH: usize = 32;

/// Shared compact key dictionary (`0..48`). Map keys matching an entry encode as
/// CBOR unsigned integer `idx` (`0..=47`); all other keys encode as UTF-8 text strings.
pub const CBOR_KEY_DICT: &[&str] = &[
    "jsonrpc",
    "method",
    "params",
    "report",
    "hello",
    "ping_result",
    "ops_result",
    "boot_id",
    "iface",
    "uptime",
    "cpu",
    "cpu_steal",
    "cpu_iowait",
    "load",
    "mem_total",
    "mem_used",
    "mem_cached",
    "swap_total",
    "swap_used",
    "disk_total",
    "disk_used",
    "disk_read",
    "disk_write",
    "disks",
    "net_rx_total",
    "net_tx_total",
    "net_rx",
    "net_tx",
    "tcp",
    "udp",
    "procs",
    "temp",
    "oom_kills",
    "containers_running",
    "containers_total",
    "containers",
    "gpus",
    "smart",
    "routes",
    "services",
    "unlocks",
    "pve",
    "ssh_failed",
    "ssh_alert_ip",
    "ups",
    "zfs",
    "task_id",
    "latency",
];

fn key_to_index(key: &str) -> Option<usize> {
    CBOR_KEY_DICT.iter().position(|&k| k == key)
}

/// Encodes `val` as Self-Described CBOR (`0xD9, 0xD9, 0xF7` + item) into `out`.
pub fn encode_into(val: &Value, out: &mut Vec<u8>) -> Result<()> {
    out.extend_from_slice(&SELF_DESCRIBED_CBOR_PREFIX);
    encode_item(val, out, 0)
}

/// Encodes `val` as a newly allocated Self-Described CBOR byte vector.
pub fn encode(val: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(256);
    encode_into(val, &mut out)?;
    Ok(out)
}

fn write_type_len(out: &mut Vec<u8>, major: u8, val: u64) {
    let mt = major << 5;
    if val < 24 {
        out.push(mt | (val as u8));
    } else if val <= u64::from(u8::MAX) {
        out.push(mt | 24);
        out.push(val as u8);
    } else if val <= u64::from(u16::MAX) {
        out.push(mt | 25);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= u64::from(u32::MAX) {
        out.push(mt | 26);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(mt | 27);
        out.extend_from_slice(&val.to_be_bytes());
    }
}

fn encode_str(s: &str, out: &mut Vec<u8>) {
    write_type_len(out, 3, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn encode_item(val: &Value, out: &mut Vec<u8>, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        bail!("CBOR nesting depth exceeded {MAX_DEPTH}");
    }
    match val {
        Value::Null => out.push(0xf6),
        Value::Bool(false) => out.push(0xf4),
        Value::Bool(true) => out.push(0xf5),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                write_type_len(out, 0, u);
            } else if let Some(i) = n.as_i64() {
                if i >= 0 {
                    write_type_len(out, 0, i as u64);
                } else {
                    // RFC 8949 major type 1 encodes `-1 - n`, which equals `!i` in two's complement.
                    write_type_len(out, 1, (!i) as u64);
                }
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    bail!("non-finite float cannot be encoded in JSON-compatible CBOR");
                }
                out.push(0xfb);
                out.extend_from_slice(&f.to_bits().to_be_bytes());
            } else {
                bail!("unsupported JSON number representation");
            }
        }
        Value::String(s) => encode_str(s, out),
        Value::Array(arr) => {
            write_type_len(out, 4, arr.len() as u64);
            for elem in arr {
                encode_item(elem, out, depth + 1)?;
            }
        }
        Value::Object(map) => {
            write_type_len(out, 5, map.len() as u64);
            for (k, v) in map {
                if let Some(idx) = key_to_index(k) {
                    write_type_len(out, 0, idx as u64);
                } else {
                    encode_str(k, out);
                }
                encode_item(v, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub fn decode_f16(bits: u16) -> f64 {
    let sign_bit = u64::from(bits & 0x8000) << 48;
    let exp = (bits >> 10) & 0x1f;
    let mant = bits & 0x03ff;
    if exp == 0 {
        if mant == 0 {
            f64::from_bits(sign_bit)
        } else {
            let sign = if sign_bit != 0 { -1.0 } else { 1.0 };
            sign * f64::from(mant) * (1.0 / 16_777_216.0)
        }
    } else if exp == 31 {
        if mant == 0 {
            if sign_bit != 0 {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        } else {
            f64::NAN
        }
    } else {
        let exp64 = (u64::from(exp) + 1023 - 15) << 52;
        let mant64 = u64::from(mant) << 42;
        f64::from_bits(sign_bit | exp64 | mant64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_bytes_match_the_published_wire_format() -> Result<()> {
        // Self-described map: method (index 1), unknown text key, signed argument.
        let expected = [0xd9, 0xd9, 0xf7, 0xa2, 1, 0x61, b'x', 0x61, b'z', 0x38, 24];
        let object = json!({"method": "x", "z": -25});
        assert_eq!(encode(&object)?, expected);
        let mut buffer = vec![0];
        encode_into(&object, &mut buffer)?;
        assert_eq!(buffer[0], 0);
        assert_eq!(buffer[1..], expected);
        Ok(())
    }

    #[test]
    fn binary16_subnormals_and_signed_zero_keep_their_values() {
        assert_eq!(decode_f16(0x8000).to_bits(), (-0.0f64).to_bits());
        assert_eq!(decode_f16(0x0001), 2f64.powi(-24));
        assert_eq!(decode_f16(0x7bff), 65504.0);
        assert!(decode_f16(0xffff).is_nan());
    }
}
