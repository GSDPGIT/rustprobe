//! Shared telemetry frame format with endpoint-specific reader policies.
use anyhow::{ensure, Context, Result};
use serde_json::Value;

#[macro_use]
#[path = "../../test-support/scenarios.rs"]
mod scenarios;

mod decode;
pub mod telemetry;

pub use decode::{decode, Receiver};

// Unlike sparse metrics, an identity requires both fields on the wire.
// Default only represents an unconfigured local agent.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpsIdentity {
    pub node: String,
    pub deployment: String,
}

// The CLI, relay and agent all exchange this same opaque envelope.
// Only older senders may omit the public key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SignedCommand {
    pub payload_b64: String,
    pub sig_b64: String,
    #[serde(default = "String::new")]
    pub pubkey_b64: String,
}

/// Standard RFC 8949 Self-Described CBOR Tag `55799` (`0xd9f7`) 3-byte prefix.
pub const SELF_DESCRIBED_CBOR_PREFIX: [u8; 3] = [0xD9, 0xD9, 0xF7];

/// Outbound Agent nesting budget. The two receivers have separate limits.
pub const MAX_DEPTH: usize = 32;

// Wire numbers are explicit so editing or regrouping the table cannot
// silently renumber a key. Generate both directions; encoding no longer
// walks all 48 strings for every metric.
macro_rules! dictionary {
    ($($id:literal => $key:literal,)+) => {
        pub const CBOR_KEY_DICT: &[&str] = &{
            let mut entries = [""; 48];
            $(entries[$id] = $key;)+
            entries
        };

        fn key_to_index(field: &str) -> Option<u64> {
            match field {
                $($key => Some($id),)+
                _unknown => None,
            }
        }
    };
}

dictionary! {
    0 => "jsonrpc",
    1 => "method",
    2 => "params",
    3 => "report",
    4 => "hello",
    5 => "ping_result",
    6 => "ops_result",
    7 => "boot_id",
    8 => "iface",
    9 => "uptime",
    10 => "cpu",
    11 => "cpu_steal",
    12 => "cpu_iowait",
    13 => "load",
    14 => "mem_total",
    15 => "mem_used",
    16 => "mem_cached",
    17 => "swap_total",
    18 => "swap_used",
    19 => "disk_total",
    20 => "disk_used",
    21 => "disk_read",
    22 => "disk_write",
    23 => "disks",
    24 => "net_rx_total",
    25 => "net_tx_total",
    26 => "net_rx",
    27 => "net_tx",
    28 => "tcp",
    29 => "udp",
    30 => "procs",
    31 => "temp",
    32 => "oom_kills",
    33 => "containers_running",
    34 => "containers_total",
    35 => "containers",
    36 => "gpus",
    37 => "smart",
    38 => "routes",
    39 => "services",
    40 => "unlocks",
    41 => "pve",
    42 => "ssh_failed",
    43 => "ssh_alert_ip",
    44 => "ups",
    45 => "zfs",
    46 => "task_id",
    47 => "latency",
}

/// Encodes `val` as Self-Described CBOR (`0xD9, 0xD9, 0xF7` + item) into `out`.
/// On failure, `out` is truncated back to its length before the call.
pub fn encode_into(val: &Value, out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    out.extend_from_slice(&SELF_DESCRIBED_CBOR_PREFIX);
    encode_item(val, out, 0).inspect_err(|_| out.truncate(start))
}

/// Encodes `val` as a newly allocated Self-Described CBOR byte vector.
pub fn encode(val: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(256);
    encode_into(val, &mut out).map(|()| out)
}

fn write_type_len(out: &mut Vec<u8>, major: u8, val: u64) {
    let tag = major << 5;
    let (width, extra) = match val {
        0..=23 => (0, val as u8),
        24..=0xff => (1, 24),
        0x100..=0xffff => (2, 25),
        0x1_0000..=0xffff_ffff => (4, 26),
        _ => (8, 27),
    };
    out.push(tag | extra);
    if width > 0 {
        out.extend_from_slice(&val.to_be_bytes()[8 - width..]);
    }
}

fn encode_str(s: &str, out: &mut Vec<u8>) {
    write_type_len(out, 3, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn encode_item(val: &Value, out: &mut Vec<u8>, depth: usize) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "CBOR nesting depth exceeded {MAX_DEPTH}");
    match val {
        Value::Null => out.push(0xf6),
        Value::Bool(false) => out.push(0xf4),
        Value::Bool(true) => out.push(0xf5),
        // Preserve integer payloads beyond the exact range of f64.
        Value::Number(n) => match (n.as_u64(), n.as_i64()) {
            (Some(value), _) => write_type_len(out, 0, value),
            (None, Some(negative)) => write_type_len(out, 1, (!negative) as u64),
            (None, None) => {
                let float = n.as_f64().context("unsupported JSON number representation")?;
                ensure!(float.is_finite(), "non-finite float cannot be encoded in JSON-compatible CBOR");
                out.push(0xfb);
                out.extend_from_slice(&float.to_be_bytes());
            }
        },
        Value::String(s) => encode_str(s, out),
        Value::Array(arr) => {
            write_type_len(out, 4, arr.len() as u64);
            return arr.iter().try_for_each(|elem| encode_item(elem, out, depth + 1));
        }
        Value::Object(map) => {
            write_type_len(out, 5, map.len() as u64);
            return map.iter().try_for_each(|(k, v)| {
                match key_to_index(k) {
                    Some(id) => write_type_len(out, 0, id),
                    None => encode_str(k, out),
                }
                encode_item(v, out, depth + 1)
            });
        }
    }
    anyhow::Ok(())
}

pub fn decode_f16(bits: u16) -> f64 {
    let sign_bit = u64::from(bits & 0x8000) << 48;
    let exp = (bits >> 10) & 0x1f;
    let mant = bits & 0x03ff;
    match (exp, mant) {
        (0, _) => {
            // The signed scale preserves -0.0 as well as exact subnormal values.
            let unit = f64::from_bits(sign_bit | ((1023 - 24) << 52));
            unit * f64::from(mant)
        }
        (31, 0) => f64::from_bits(sign_bit | f64::INFINITY.to_bits()),
        (31, _) => f64::NAN,
        (normal_exp, _) => {
            let biased = u64::from(normal_exp) + 1023 - 15;
            f64::from_bits(sign_bit | (biased << 52) | (u64::from(mant) << 42))
        }
    }
}

scenarios! {
    @check {
        frame_bytes_match_the_published_wire_format {
            for (index, key) in CBOR_KEY_DICT.iter().enumerate() {
                assert_eq!(key_to_index(key), Some(index as u64), "{key}");
            }
            assert_eq!(key_to_index("user-defined"), None);
            // Self-described map: method (index 1), unknown text key, signed argument.
            let expected = [0xd9, 0xd9, 0xf7, 0xa2, 1, 0x61, b'x', 0x61, b'z', 0x38, 24];
            let object = serde_json::json!({"method": "x", "z": -25});
            assert_eq!(encode(&object)?, expected);
            let mut buffer = vec![0];
            encode_into(&object, &mut buffer)?;
            assert_eq!(buffer[0], 0);
            assert_eq!(buffer[1..], expected);
        }

        binary16_subnormals_and_signed_zero_keep_their_values {
            assert_eq!(decode_f16(0x8000).to_bits(), (-0.0f64).to_bits());
            assert_eq!(decode_f16(0x0001), 2f64.powi(-24));
            assert_eq!(decode_f16(0x7bff), 65504.0);
            assert!(decode_f16(0xffff).is_nan());
        }

        encode_into_truncates_on_depth_error_and_indef_text_rejects_bytes {
            let mut nested = serde_json::json!(1);
            for _ in 0..40 {
                nested = serde_json::json!([nested]);
            }
            let mut out = vec![0xaa, 0xbb];
            assert!(encode_into(&nested, &mut out).is_err());
            assert_eq!(out, vec![0xaa, 0xbb]);

            // Indefinite text string (0x7f) containing a byte-string chunk (0x41, 0x61) + break (0xff)
            let malformed = [0x7f, 0x41, b'a', 0xff];
            assert!(decode(&malformed, Receiver::Hub).is_err());
        }
    }
}
