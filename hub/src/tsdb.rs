//! Pure-Rust Gorilla XOR + Delta-of-Delta + ZigZag varint time-series block
//! encoder/decoder with a versioned integrity check for compact hourly `metric_chunk`
//! blobs in SQLite.

use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

const CHUNK_MAGIC: &[u8; 5] = b"RPTS2";
const CHECKSUM_LEN: usize = 16;
const MAX_SAMPLES_PER_CHUNK: usize = 4096;

/// One minute-resolution metric row packed into or unpacked from a `metric_chunk`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricSample {
    pub ts: i64,
    pub cpu: f64,
    pub cpu_max: f64,
    pub mem_used: i64,
    pub swap_used: i64,
    pub disk_used: i64,
    pub net_rx: i64,
    pub net_tx: i64,
    pub net_rx_max: i64,
    pub net_tx_max: i64,
    pub tcp: i64,
    pub udp: i64,
    pub procs: i64,
    pub disk_read: i64,
    pub disk_write: i64,
    pub temp: f64,
    pub cpu_steal: f64,
}

pub fn zigzag_encode(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

pub fn zigzag_decode(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    used: u8,
}

impl BitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self { bytes: Vec::with_capacity(cap), cur: 0, used: 0 }
    }

    fn write_bit(&mut self, bit: bool) {
        if bit {
            self.cur |= 1 << (7 - self.used);
        }
        self.used += 1;
        if self.used == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.used = 0;
        }
    }

    /// Writes the lowest `count` (`0..=64`) bits of `val`, MSB-first.
    fn write_bits(&mut self, val: u64, mut count: u8) {
        while count > 0 {
            let free = 8 - self.used;
            if count >= free {
                let shift = count - free;
                let mask = if free == 8 { 0xff } else { (1u8 << free) - 1 };
                let part = ((val >> shift) as u8) & mask;
                self.cur |= part;
                self.bytes.push(self.cur);
                self.cur = 0;
                self.used = 0;
                count -= free;
            } else {
                let mask = (1u8 << count) - 1;
                let part = (val as u8) & mask;
                self.cur |= part << (free - count);
                self.used += count;
                count = 0;
            }
        }
    }

    fn write_varint(&mut self, mut val: u64) {
        loop {
            let byte = (val & 0x7f) as u8;
            val >>= 7;
            if val == 0 {
                self.write_bits(u64::from(byte), 8);
                break;
            }
            self.write_bits(u64::from(byte | 0x80), 8);
        }
    }

    fn write_zigzag(&mut self, val: i64) {
        self.write_varint(zigzag_encode(val));
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, byte_pos: 0, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Result<bool> {
        let Some(&b) = self.bytes.get(self.byte_pos) else {
            bail!("unexpected EOF reading TSDB bit");
        };
        let bit = ((b >> (7 - self.bit_pos)) & 1) != 0;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit)
    }

    fn read_bits(&mut self, mut count: u8) -> Result<u64> {
        if count > 64 {
            bail!("cannot read more than 64 bits at once");
        }
        let mut out = 0u64;
        while count > 0 {
            let Some(&b) = self.bytes.get(self.byte_pos) else {
                bail!("unexpected EOF reading {count} TSDB bits");
            };
            let avail = 8 - self.bit_pos;
            let take = count.min(avail);
            let shift = avail - take;
            let mask = if take == 8 { 0xff } else { (1u8 << take) - 1 };
            let part = (b >> shift) & mask;
            out = if take == 64 { u64::from(part) } else { (out << take) | u64::from(part) };
            self.bit_pos += take;
            if self.bit_pos == 8 {
                self.bit_pos = 0;
                self.byte_pos += 1;
            }
            count -= take;
        }
        Ok(out)
    }

    fn read_varint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_bits(8)? as u8;
            if shift == 63 && byte > 1 {
                bail!("varint overflow in TSDB chunk");
            }
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        bail!("unterminated varint in TSDB chunk")
    }

    fn read_zigzag(&mut self) -> Result<i64> {
        Ok(zigzag_decode(self.read_varint()?))
    }
}

fn encode_timestamps(w: &mut BitWriter, samples: &[MetricSample]) {
    if samples.is_empty() {
        return;
    }
    w.write_zigzag(samples[0].ts);
    if samples.len() == 1 {
        return;
    }
    let mut prev_ts = samples[1].ts;
    let mut prev_delta = i128::from(prev_ts) - i128::from(samples[0].ts);
    // First delta is typically 60s; encode via ZigZag varint if fits i64, else escape.
    if let Ok(d64) = i64::try_from(prev_delta) {
        w.write_bit(false);
        w.write_zigzag(d64);
    } else {
        w.write_bit(true);
        w.write_bits(prev_ts as u64, 64);
    }
    for s in &samples[2..] {
        let delta = i128::from(s.ts) - i128::from(prev_ts);
        let dod = delta - prev_delta;
        if dod == 0 {
            w.write_bit(false);
        } else if (-63..=64).contains(&dod) {
            w.write_bits(0b10, 2);
            w.write_bits(((dod + 63) as u64) & 0x7f, 7);
        } else if (-255..=256).contains(&dod) {
            w.write_bits(0b110, 3);
            w.write_bits(((dod + 255) as u64) & 0x1ff, 9);
        } else if (-2047..=2048).contains(&dod) {
            w.write_bits(0b1110, 4);
            w.write_bits(((dod + 2047) as u64) & 0xfff, 12);
        } else {
            w.write_bits(0b1111, 4);
            w.write_bits(s.ts as u64, 64);
        }
        prev_delta = delta;
        prev_ts = s.ts;
    }
}

fn decode_timestamps(r: &mut BitReader<'_>, count: usize) -> Result<Vec<i64>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(count);
    let ts0 = r.read_zigzag()?;
    out.push(ts0);
    if count == 1 {
        return Ok(out);
    }
    let mut prev_ts = if r.read_bit()? {
        r.read_bits(64)? as i64
    } else {
        let d = r.read_zigzag()?;
        ts0.checked_add(d).ok_or_else(|| anyhow!("timestamp overflow in TSDB chunk"))?
    };
    out.push(prev_ts);
    let mut prev_delta = i128::from(prev_ts) - i128::from(ts0);
    for _ in 2..count {
        let cur_ts = if !r.read_bit()? {
            let next = i128::from(prev_ts) + prev_delta;
            i64::try_from(next).map_err(|_| anyhow!("timestamp dod=0 overflow"))?
        } else if !r.read_bit()? {
            let dod = i128::from(r.read_bits(7)?) - 63;
            let delta = prev_delta + dod;
            let next = i128::from(prev_ts) + delta;
            prev_delta = delta;
            i64::try_from(next).map_err(|_| anyhow!("timestamp dod7 overflow"))?
        } else if !r.read_bit()? {
            let dod = i128::from(r.read_bits(9)?) - 255;
            let delta = prev_delta + dod;
            let next = i128::from(prev_ts) + delta;
            prev_delta = delta;
            i64::try_from(next).map_err(|_| anyhow!("timestamp dod9 overflow"))?
        } else if !r.read_bit()? {
            let dod = i128::from(r.read_bits(12)?) - 2047;
            let delta = prev_delta + dod;
            let next = i128::from(prev_ts) + delta;
            prev_delta = delta;
            i64::try_from(next).map_err(|_| anyhow!("timestamp dod12 overflow"))?
        } else {
            let raw = r.read_bits(64)? as i64;
            prev_delta = i128::from(raw) - i128::from(prev_ts);
            raw
        };
        out.push(cur_ts);
        prev_ts = cur_ts;
    }
    Ok(out)
}

fn encode_floats(w: &mut BitWriter, samples: &[MetricSample], get: fn(&MetricSample) -> f64) {
    if samples.is_empty() {
        return;
    }
    let mut prev = get(&samples[0]).to_bits();
    w.write_bits(prev, 64);
    let mut prev_lead: u8 = u8::MAX;
    let mut prev_trail: u8 = 0;
    for s in &samples[1..] {
        let cur = get(s).to_bits();
        let xor = cur ^ prev;
        if xor == 0 {
            w.write_bit(false);
        } else {
            w.write_bit(true);
            let lead = (xor.leading_zeros() as u8).min(31);
            let trail = xor.trailing_zeros() as u8;
            if prev_lead != u8::MAX && lead >= prev_lead && trail >= prev_trail {
                w.write_bit(false);
                let sig = 64 - prev_lead - prev_trail;
                w.write_bits(xor >> prev_trail, sig);
            } else {
                w.write_bit(true);
                let sig = 64 - lead - trail;
                w.write_bits(u64::from(lead), 5);
                w.write_bits(u64::from(sig - 1), 6);
                w.write_bits(xor >> trail, sig);
                prev_lead = lead;
                prev_trail = trail;
            }
        }
        prev = cur;
    }
}

fn decode_floats(r: &mut BitReader<'_>, count: usize) -> Result<Vec<f64>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(count);
    let mut prev = r.read_bits(64)?;
    out.push(f64::from_bits(prev));
    let mut prev_lead: u8 = u8::MAX;
    let mut prev_trail: u8 = 0;
    for _ in 1..count {
        if !r.read_bit()? {
            out.push(f64::from_bits(prev));
            continue;
        }
        let xor = if !r.read_bit()? {
            if prev_lead == u8::MAX {
                bail!("corrupt Gorilla float window reference before initialization");
            }
            let sig = 64u8
                .checked_sub(prev_lead.saturating_add(prev_trail))
                .filter(|&s| s > 0)
                .ok_or_else(|| anyhow!("invalid Gorilla float window"))?;
            let bits = r.read_bits(sig)?;
            bits << prev_trail
        } else {
            let lead = r.read_bits(5)? as u8;
            let sig = (r.read_bits(6)? as u8) + 1;
            if lead.saturating_add(sig) > 64 {
                bail!("corrupt Gorilla float lead={lead} sig={sig}");
            }
            let trail = 64 - lead - sig;
            let bits = r.read_bits(sig)?;
            prev_lead = lead;
            prev_trail = trail;
            bits << trail
        };
        prev ^= xor;
        out.push(f64::from_bits(prev));
    }
    Ok(out)
}

fn encode_ints(w: &mut BitWriter, samples: &[MetricSample], get: fn(&MetricSample) -> i64) {
    if samples.is_empty() {
        return;
    }
    let mut prev = get(&samples[0]);
    w.write_zigzag(prev);
    for s in &samples[1..] {
        let cur = get(s);
        let delta = cur.wrapping_sub(prev);
        if delta == 0 {
            w.write_bit(false);
        } else {
            w.write_bit(true);
            w.write_zigzag(delta);
        }
        prev = cur;
    }
}

fn decode_ints(r: &mut BitReader<'_>, count: usize) -> Result<Vec<i64>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(count);
    let mut prev = r.read_zigzag()?;
    out.push(prev);
    for _ in 1..count {
        if r.read_bit()? {
            let delta = r.read_zigzag()?;
            prev = prev.wrapping_add(delta);
        }
        out.push(prev);
    }
    Ok(out)
}

/// Encodes up to `MAX_SAMPLES_PER_CHUNK` minute samples into a checksummed `RPTS2` blob.
pub fn encode_chunk(samples: &[MetricSample]) -> Result<Vec<u8>> {
    if samples.len() > MAX_SAMPLES_PER_CHUNK {
        bail!("TSDB chunk has {} samples, max is {MAX_SAMPLES_PER_CHUNK}", samples.len());
    }
    let mut writer = BitWriter::with_capacity(samples.len() * 12 + 16);
    for &b in CHUNK_MAGIC {
        writer.write_bits(u64::from(b), 8);
    }
    let count = samples.len() as u16;
    for b in count.to_le_bytes() {
        writer.write_bits(u64::from(b), 8);
    }
    if samples.is_empty() {
        return Ok(append_checksum(writer.finish()));
    }

    encode_timestamps(&mut writer, samples);

    encode_floats(&mut writer, samples, |s| s.cpu);
    encode_floats(&mut writer, samples, |s| s.cpu_max);
    encode_floats(&mut writer, samples, |s| s.temp);
    encode_floats(&mut writer, samples, |s| s.cpu_steal);

    encode_ints(&mut writer, samples, |s| s.mem_used);
    encode_ints(&mut writer, samples, |s| s.swap_used);
    encode_ints(&mut writer, samples, |s| s.disk_used);
    encode_ints(&mut writer, samples, |s| s.net_rx);
    encode_ints(&mut writer, samples, |s| s.net_tx);
    encode_ints(&mut writer, samples, |s| s.net_rx_max);
    encode_ints(&mut writer, samples, |s| s.net_tx_max);
    encode_ints(&mut writer, samples, |s| s.tcp);
    encode_ints(&mut writer, samples, |s| s.udp);
    encode_ints(&mut writer, samples, |s| s.procs);
    encode_ints(&mut writer, samples, |s| s.disk_read);
    encode_ints(&mut writer, samples, |s| s.disk_write);

    Ok(append_checksum(writer.finish()))
}

fn append_checksum(mut data: Vec<u8>) -> Vec<u8> {
    let digest = Sha256::digest(&data);
    data.extend_from_slice(&digest[..CHECKSUM_LEN]);
    data
}

/// Decodes a v1 or v2 time-series blob back into its exact sequence of `MetricSample`s.
pub fn decode_chunk(blob: &[u8]) -> Result<Vec<MetricSample>> {
    if blob.len() < 7 {
        bail!("TSDB chunk too short ({} bytes)", blob.len());
    }
    let blob = match crate::storage_header::version(&blob[..5], b"TS") {
        Some(2) => {
            let Some(offset) = blob.len().checked_sub(CHECKSUM_LEN).filter(|offset| *offset >= 7) else {
                bail!("TSDB checksum missing");
            };
            let (data, checksum) = blob.split_at(offset);
            if Sha256::digest(data)[..CHECKSUM_LEN] != *checksum {
                bail!("TSDB chunk checksum mismatch");
            }
            data
        }
        Some(1) => blob,
        _ => bail!("invalid TSDB chunk magic"),
    };
    let count = usize::from(u16::from_le_bytes([blob[5], blob[6]]));
    if count > MAX_SAMPLES_PER_CHUNK {
        bail!("TSDB chunk sample count {count} exceeds ceiling");
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut reader = BitReader::new(&blob[7..]);

    let ts = decode_timestamps(&mut reader, count)?;
    let cpu = decode_floats(&mut reader, count)?;
    let cpu_max = decode_floats(&mut reader, count)?;
    let temp = decode_floats(&mut reader, count)?;
    let cpu_steal = decode_floats(&mut reader, count)?;

    let mem_used = decode_ints(&mut reader, count)?;
    let swap_used = decode_ints(&mut reader, count)?;
    let disk_used = decode_ints(&mut reader, count)?;
    let net_rx = decode_ints(&mut reader, count)?;
    let net_tx = decode_ints(&mut reader, count)?;
    let net_rx_max = decode_ints(&mut reader, count)?;
    let net_tx_max = decode_ints(&mut reader, count)?;
    let tcp = decode_ints(&mut reader, count)?;
    let udp = decode_ints(&mut reader, count)?;
    let procs = decode_ints(&mut reader, count)?;
    let disk_read = decode_ints(&mut reader, count)?;
    let disk_write = decode_ints(&mut reader, count)?;

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(MetricSample {
            ts: ts[i],
            cpu: cpu[i],
            cpu_max: cpu_max[i],
            mem_used: mem_used[i],
            swap_used: swap_used[i],
            disk_used: disk_used[i],
            net_rx: net_rx[i],
            net_tx: net_tx[i],
            net_rx_max: net_rx_max[i],
            net_tx_max: net_tx_max[i],
            tcp: tcp[i],
            udp: udp[i],
            procs: procs[i],
            disk_read: disk_read[i],
            disk_write: disk_write[i],
            temp: temp[i],
            cpu_steal: cpu_steal[i],
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zigzag_handles_extremes_cleanly() {
        for v in [0i64, 1, -1, 60, -60, i64::MAX, i64::MIN, 1_700_000_000] {
            assert_eq!(zigzag_decode(zigzag_encode(v)), v);
        }
    }

    #[test]
    fn gorilla_tsdb_round_trips_60_minute_hour_compactly_and_losslessly() {
        let base_ts = 1_764_633_600i64;
        let mut samples = Vec::with_capacity(60);
        for m in 0..60 {
            let jitter = if m == 17 { 2 } else { 0 };
            samples.push(MetricSample {
                ts: base_ts + m * 60 + jitter,
                cpu: 12.5 + (m % 7) as f64 * 0.25,
                cpu_max: 45.0 + (m % 5) as f64 * 1.5,
                mem_used: 2_147_483_648 + m * 4096,
                swap_used: 0,
                disk_used: 10_737_418_240 + (m / 15) * 65_536,
                net_rx: 125_000 + (m % 11) * 1024,
                net_tx: 84_000 + (m % 9) * 512,
                net_rx_max: 500_000,
                net_tx_max: 320_000,
                tcp: 42 + (m % 3),
                udp: 8,
                procs: 135,
                disk_read: if m % 10 == 0 { 16_384 } else { 0 },
                disk_write: 4096,
                temp: 48.5,
                cpu_steal: 0.0,
            });
        }

        let blob = encode_chunk(&samples).unwrap();
        assert!(blob.starts_with(CHUNK_MAGIC));
        // Raw 60 * 17 * 8 bytes = 8160 bytes; Gorilla + DoD packs well under 800 bytes.
        assert!(blob.len() < 800, "unexpectedly large chunk: {} bytes", blob.len());

        let mut previous = blob[..blob.len() - CHECKSUM_LEN].to_vec();
        previous[..2].copy_from_slice(b"LP");
        let mut old_chunk = append_checksum(previous);
        assert_eq!(decode_chunk(&old_chunk).unwrap(), samples);
        old_chunk[0] = b'R';
        assert!(decode_chunk(&old_chunk).is_err());

        let unpacked = decode_chunk(&blob).unwrap();
        assert_eq!(unpacked, samples);
    }

    #[test]
    fn gorilla_tsdb_handles_single_sample_empty_and_extreme_values() {
        let empty = encode_chunk(&[]).unwrap();
        assert!(decode_chunk(&empty).unwrap().is_empty());

        let edge = vec![
            MetricSample {
                ts: 0,
                cpu: 0.0,
                cpu_max: 100.0,
                mem_used: i64::MAX,
                swap_used: i64::MIN,
                disk_used: 1,
                net_rx: 0,
                net_tx: -1,
                net_rx_max: 999_999_999_999,
                net_tx_max: 0,
                tcp: 65535,
                udp: 0,
                procs: 1,
                disk_read: 0,
                disk_write: i64::MAX - 7,
                temp: std::f64::consts::PI,
                cpu_steal: f64::MIN_POSITIVE,
            },
            MetricSample {
                ts: 86_400 * 400,
                cpu: 99.9999999,
                cpu_max: 0.0000001,
                mem_used: 0,
                swap_used: 42,
                disk_used: i64::MAX,
                net_rx: 123456,
                net_tx: 654321,
                net_rx_max: 0,
                net_tx_max: 777,
                tcp: 1,
                udp: 2,
                procs: 3,
                disk_read: 999,
                disk_write: 0,
                temp: 0.0,
                cpu_steal: 13.37,
            },
        ];
        let blob = encode_chunk(&edge).unwrap();
        assert_eq!(decode_chunk(&blob).unwrap(), edge);
        assert!(decode_chunk(b"BAD!!00").is_err());
        assert!(decode_chunk(&blob[..blob.len() - 3]).is_err());
    }
}
