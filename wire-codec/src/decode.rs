//! Shared CBOR reader. Frame limits and JSON-RPC method translation belong to the Hub.

use super::{decode_f16, CBOR_KEY_DICT, MAX_DEPTH, SELF_DESCRIBED_CBOR_PREFIX};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::{Map, Number, Value};

/// The receiver determines the existing depth, container, and byte-string conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receiver {
    Agent,
    Hub,
}

use Receiver::{Agent, Hub};

const HUB_MAX_DEPTH: usize = 16;

/// Decode a single bare or self-described CBOR item, rejecting trailing bytes.
pub fn decode(bytes: &[u8], receiver: Receiver) -> Result<Value> {
    if bytes.is_empty() {
        bail!("empty CBOR frame");
    }
    let rest = bytes.strip_prefix(&SELF_DESCRIBED_CBOR_PREFIX).unwrap_or(bytes);
    if rest.is_empty() && receiver == Agent {
        bail!("truncated self-described CBOR frame");
    }
    let mut reader = Decoder { rest, offset: 0, receiver };
    let value = reader.value(0)?;
    let remaining = reader.rest.len();
    if remaining != 0 {
        match receiver {
            Agent => bail!("trailing {remaining} byte(s) after CBOR root item"),
            Hub => bail!("trailing {remaining} bytes after CBOR payload"),
        }
    }
    Ok(value)
}

struct Decoder<'a> {
    rest: &'a [u8],
    offset: usize,
    receiver: Receiver,
}

impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some((bytes, rest)) = self.rest.split_at_checked(n) else {
            if self.receiver == Hub {
                bail!("unexpected EOF in CBOR frame (needed {n}, left {})", self.rest.len());
            }
            if self.offset.checked_add(n).is_none() {
                bail!("CBOR length overflow at byte {}", self.offset);
            }
            bail!("unexpected EOF reading {n} byte(s) at {}", self.offset);
        };
        self.rest = rest;
        self.offset += n;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        if self.rest.is_empty() && self.receiver == Agent {
            bail!("unexpected EOF at byte {}", self.offset);
        }
        Ok(self.take(1)?[0])
    }

    fn argument(&mut self, ai: u8) -> Result<u64> {
        match ai {
            0..=23 => Ok(u64::from(ai)),
            24 => Ok(u64::from(self.byte()?)),
            25 => Ok(u64::from(u16::from_be_bytes(self.take(2)?.try_into()?))),
            26 => Ok(u64::from(u32::from_be_bytes(self.take(4)?.try_into()?))),
            27 => Ok(u64::from_be_bytes(self.take(8)?.try_into()?)),
            _ if self.receiver == Hub => bail!("unsupported CBOR additional info {ai}"),
            31 => bail!("indefinite-length CBOR items are not supported"),
            _ => bail!("reserved CBOR additional information {ai}"),
        }
    }

    fn length(&mut self, ai: u8, kind: &str) -> Result<usize> {
        usize::try_from(self.argument(ai)?).map_err(|_| anyhow!("CBOR {kind} length overflow"))
    }

    fn key(&mut self) -> Result<String> {
        let head = self.byte()?;
        let ai = head & 0x1f;
        match head >> 5 {
            0 => {
                let idx =
                    usize::try_from(self.argument(ai)?).map_err(|_| anyhow!("CBOR key index overflow"))?;
                CBOR_KEY_DICT.get(idx).map(|&s| s.to_owned()).ok_or_else(|| match self.receiver {
                    Agent => anyhow!("unknown CBOR interned key index {idx}"),
                    Hub => anyhow!("unknown CBOR dictionary key index {idx}"),
                })
            }
            3 => self.text(ai, "string key", "text key", "map key"),
            major => bail!("unsupported CBOR map key major type {major}"),
        }
    }

    // Only the Hub accepts indefinite text, arrays and maps. A missing break
    // must still read the next item so truncation reports the usual EOF error.
    fn items<T>(
        &mut self,
        len: Option<usize>,
        mut output: T,
        mut read: impl FnMut(&mut Self, &mut T) -> Result<()>,
    ) -> Result<T> {
        if let Some(n) = len {
            for _ in 0..n {
                read(self, &mut output)?;
            }
            return Ok(output);
        }
        while self.rest.first() != Some(&0xff) {
            read(self, &mut output)?;
        }
        self.take(1)?;
        Ok(output)
    }

    fn byte_string(&mut self, ai: u8) -> Result<Value> {
        let n = self.length(ai, "byte string")?;
        let bytes = self.take(n)?;
        Ok(match self.receiver {
            Agent => Value::from(bytes),
            Hub => Value::String(base64::engine::general_purpose::STANDARD.encode(bytes)),
        })
    }

    fn text(&mut self, ai: u8, agent: &str, hub: &str, context: &str) -> Result<String> {
        let kind = match self.receiver {
            Agent => agent,
            Hub => hub,
        };
        let n = self.length(ai, kind)?;
        let bytes = self.take(n)?;
        let text = std::str::from_utf8(bytes).map_err(|_| anyhow!("invalid UTF-8 in CBOR {context}"))?;
        Ok(text.to_owned())
    }

    fn container(&mut self, ai: u8, map: bool) -> Result<(Option<usize>, usize)> {
        if ai == 31 && self.receiver == Hub {
            return Ok((None, 0));
        }
        let kind = if map { "map" } else { "array" };
        let len = self.length(ai, kind)?;
        let rem = self.rest.len();
        let min_bytes = if map { len.saturating_mul(2) } else { len };
        if min_bytes > rem {
            if self.receiver == Hub {
                bail!("CBOR {kind} length {len} exceeds remaining bytes {rem}");
            }
            let unit = if map { "entries" } else { "items" };
            bail!("CBOR {kind} claims {len} {unit} with only {rem} byte(s) remaining");
        }
        let reserve = match self.receiver {
            Agent => 1024,
            Hub if map => 128,
            Hub => 256,
        };
        Ok((Some(len), len.min(reserve)))
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        match self.receiver {
            Agent if depth > MAX_DEPTH => bail!("CBOR nesting depth exceeded {MAX_DEPTH}"),
            Hub if depth > HUB_MAX_DEPTH => bail!("CBOR nesting exceeds max depth {HUB_MAX_DEPTH}"),
            Agent | Hub => {}
        }
        let head = self.byte()?;
        let ai = head & 0x1f;
        match head >> 5 {
            0 => Ok(Value::from(self.argument(ai)?)),
            1 => {
                let arg = self.argument(ai)?;
                if arg > i64::MAX as u64 {
                    match self.receiver {
                        Agent => bail!("CBOR negative integer -1 - {arg} overflows i64"),
                        Hub => bail!("CBOR negative integer below i64::MIN"),
                    }
                }
                Ok(Value::from(!(arg as i64)))
            }
            2 => self.byte_string(ai),
            3 if ai == 31 && self.receiver == Hub => self
                .items(None, String::new(), |reader, out| {
                    let head = reader.byte()?;
                    let (major, chunk_ai) = (head >> 5, head & 0x1f);
                    if major != 3 || chunk_ai == 31 {
                        bail!("non-text chunk inside indefinite CBOR text");
                    }
                    reader
                        .text(chunk_ai, "text string", "text", "text string")
                        .map(|chunk| out.push_str(&chunk))
                })
                .map(Value::String),
            3 => self.text(ai, "text string", "text", "text string").map(Value::String),
            4 => {
                let (len, cap) = self.container(ai, false)?;
                self.items(len, Vec::with_capacity(cap), |reader, out| {
                    reader.value(depth + 1).map(|v| out.push(v))
                })
                .map(Value::Array)
            }
            5 => {
                let (len, cap) = self.container(ai, true)?;
                self.items(len, Map::with_capacity(cap), |reader, out| {
                    let key = reader.key()?;
                    reader.value(depth + 1).map(|v| {
                        out.insert(key, v);
                    })
                })
                .map(Value::Object)
            }
            6 => {
                self.argument(ai)?;
                self.value(depth + 1)
            }
            _ => self.simple(ai),
        }
    }

    fn simple(&mut self, ai: u8) -> Result<Value> {
        let (value, kind) = match ai {
            20 | 21 => return Ok(Value::Bool(ai == 21)),
            22 | 23 => return Ok(Value::Null),
            25 => (decode_f16(self.argument(ai)? as u16), "f16"),
            26 => (f64::from(f32::from_bits(self.argument(ai)? as u32)), "f32"),
            27 => (f64::from_bits(self.argument(ai)?), "f64"),
            _ if self.receiver == Agent => bail!("unsupported CBOR simple/float additional info {ai}"),
            _ => bail!("unsupported CBOR simple/float info {ai}"),
        };
        Number::from_f64(value).map(Value::Number).ok_or_else(|| match self.receiver {
            Agent => anyhow!("non-finite CBOR float {value}"),
            Hub => anyhow!("non-finite {kind} in CBOR"),
        })
    }
}

scenarios! {
    @check {
        receivers_keep_separate_depth_budgets {
            for (receiver, limit) in [(Agent, 32), (Hub, 16)] {
                let mut frame = vec![0xc1; limit]; // Nested tags count toward the recursive budget.
                frame.push(0xf6);
                assert_eq!(decode(&frame, receiver)?, Value::Null);
                frame.insert(0, 0x81);
                assert!(decode(&frame, receiver).is_err());
            }
        }

        only_hub_accepts_indefinite_text_arrays_and_maps {
            let frame = [0xbf, 2, 0x9f, 0x7f, 0x61, b'a', 0x61, b'b', 0xff, 0xff, 0xff];
            assert_eq!(decode(&frame, Hub)?, serde_json::json!({"params": ["ab"]}));
            assert!(decode(&frame[..frame.len() - 1], Hub).is_err());
            for start in [0, 2, 3] {
                let error = decode(&frame[start..], Agent).expect_err("indefinite item");
                assert_eq!(error.to_string(), "indefinite-length CBOR items are not supported", "offset {start}");
            }
            for receiver in [Agent, Hub] {
                assert!(decode(&[0x5f, 0xff], receiver).is_err());
            }
        }

        truncated_argument_keeps_endpoint_diagnostics {
            for (endpoint, diagnostic) in [
                (Agent, "unexpected EOF reading 2 byte(s) at 1"),
                (Hub, "unexpected EOF in CBOR frame (needed 2, left 1)"),
            ] {
                let error = decode(&[0x19, 0x01], endpoint).expect_err("truncated integer");
                assert_eq!(error.to_string(), diagnostic);
            }
        }
    }
}
