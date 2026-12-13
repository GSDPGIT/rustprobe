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
            3 => {
                let len = self.length(ai, if self.receiver == Agent { "string key" } else { "text key" })?;
                let key = std::str::from_utf8(self.take(len)?)
                    .map_err(|_| anyhow!("invalid UTF-8 in CBOR map key"))?;
                Ok(key.to_owned())
            }
            major => bail!("unsupported CBOR map key major type {major}"),
        }
    }

    // Only the Hub accepts indefinite text, arrays and maps. A missing break
    // must still read the next item so truncation reports the usual EOF error.
    fn items(&mut self, len: Option<usize>, mut read: impl FnMut(&mut Self) -> Result<()>) -> Result<()> {
        if let Some(n) = len {
            for _ in 0..n {
                read(self)?;
            }
        } else {
            while self.rest.first() != Some(&0xff) {
                read(self)?;
            }
            self.take(1)?;
        }
        Ok(())
    }

    fn count(&mut self, ai: u8, map: bool) -> Result<Option<usize>> {
        if ai == 31 && self.receiver == Hub {
            return Ok(None);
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
        Ok(Some(len))
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        match self.receiver {
            Agent if depth > MAX_DEPTH => bail!("CBOR nesting depth exceeded {MAX_DEPTH}"),
            Hub if depth > HUB_MAX_DEPTH => bail!("CBOR nesting exceeds max depth {HUB_MAX_DEPTH}"),
            _ => {}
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
            2 => {
                let len = self.length(ai, "byte string")?;
                let bytes = self.take(len)?;
                Ok(match self.receiver {
                    Agent => Value::Array(bytes.iter().copied().map(Value::from).collect()),
                    Hub => Value::String(base64::engine::general_purpose::STANDARD.encode(bytes)),
                })
            }
            3 if ai == 31 && self.receiver == Hub => {
                let mut out = String::new();
                self.items(None, |reader| {
                    let Value::String(chunk) = reader.value(depth + 1)? else {
                        bail!("non-text chunk inside indefinite CBOR text");
                    };
                    out.push_str(&chunk);
                    Ok(())
                })?;
                Ok(Value::String(out))
            }
            3 => {
                let len = self.length(ai, if self.receiver == Agent { "text string" } else { "text" })?;
                let text = std::str::from_utf8(self.take(len)?)
                    .map_err(|_| anyhow!("invalid UTF-8 in CBOR text string"))?;
                Ok(Value::String(text.to_owned()))
            }
            4 => {
                let len = self.count(ai, false)?;
                let cap = if self.receiver == Agent { 1024 } else { 256 };
                let mut arr = Vec::with_capacity(len.unwrap_or(0).min(cap));
                self.items(len, |reader| {
                    arr.push(reader.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Array(arr))
            }
            5 => {
                let len = self.count(ai, true)?;
                let cap = if self.receiver == Agent { 1024 } else { 128 };
                let mut map = Map::with_capacity(len.unwrap_or(0).min(cap));
                self.items(len, |reader| {
                    let key = reader.key()?;
                    map.insert(key, reader.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Object(map))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn receivers_keep_separate_depth_budgets() -> Result<()> {
        for (receiver, limit) in [(Agent, 32), (Hub, 16)] {
            let mut frame = vec![0xc1; limit]; // Nested tags count toward the recursive budget.
            frame.push(0xf6);
            assert_eq!(decode(&frame, receiver)?, Value::Null);
            frame.insert(0, 0x81);
            assert!(decode(&frame, receiver).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_hub_accepts_indefinite_text_arrays_and_maps() -> Result<()> {
        let frame = [0xbf, 2, 0x9f, 0x7f, 0x61, b'a', 0x61, b'b', 0xff, 0xff, 0xff];
        assert_eq!(decode(&frame, Hub)?, json!({"params": ["ab"]}));
        assert!(decode(&frame[..frame.len() - 1], Hub).is_err());
        for start in [0, 2, 3] {
            assert_eq!(
                decode(&frame[start..], Agent).expect_err("indefinite item").to_string(),
                "indefinite-length CBOR items are not supported"
            );
        }
        for receiver in [Agent, Hub] {
            assert!(decode(&[0x5f, 0xff], receiver).is_err());
        }
        Ok(())
    }

    #[test]
    fn truncated_argument_keeps_endpoint_diagnostics() {
        let frame = [0x19, 0x01];
        assert_eq!(
            decode(&frame, Agent).expect_err("truncated integer").to_string(),
            "unexpected EOF reading 2 byte(s) at 1"
        );
        assert_eq!(
            decode(&frame, Hub).expect_err("truncated integer").to_string(),
            "unexpected EOF in CBOR frame (needed 2, left 1)"
        );
    }
}
