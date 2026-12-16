//! Pure-Rust Gorilla XOR + Delta-of-Delta + ZigZag varint time-series block
//! encoder/decoder with a versioned integrity check for compact hourly `metric_chunk`
//! blobs in SQLite.

use anyhow::{anyhow, bail, Result};

const CHUNK_MAGIC: &[u8; 5] = b"RPTS2";
const CHECKSUM_LEN: usize = 16;
const MAX_SAMPLES_PER_CHUNK: usize = 4096;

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
        while count != 0 {
            let room = 8 - self.used;
            let width = count.min(room);
            count -= width;
            let part = (val >> count) as u8 & (u8::MAX >> (8 - width));
            self.cur |= part << (room - width);
            self.used += width;
            if self.used == 8 {
                self.bytes.push(std::mem::take(&mut self.cur));
                self.used = 0;
            }
        }
    }

    fn write_varint(&mut self, mut val: u64) {
        while val >= 128 {
            self.write_bits((val & 127) | 128, 8);
            val >>= 7;
        }
        self.write_bits(val, 8);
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
            let part = (b >> shift) & (u8::MAX >> (8 - take));
            out = (out << take) | u64::from(part);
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
        for shift in (0..=63).step_by(7) {
            let byte = self.read_bits(8)? as u8;
            if shift == 63 && byte > 1 {
                bail!("varint overflow in TSDB chunk");
            }
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
        }
        bail!("unterminated varint in TSDB chunk")
    }

    fn read_zigzag(&mut self) -> Result<i64> {
        Ok(zigzag_decode(self.read_varint()?))
    }
}

// The wire prefix is a run of one bits terminated by a zero. Four
// ones instead introduce an absolute timestamp. Width zero repeats the
// last delta exactly; each later bucket stores a biased difference.
const DOD: [(u8, i128); 4] = [(0, 0), (7, 63), (9, 255), (12, 2047)];

fn encode_timestamps(w: &mut BitWriter, samples: &[MetricSample]) {
    let mut times = samples.iter().map(|s| s.ts);
    let Some(first) = times.next() else { return };
    w.write_zigzag(first);
    let Some(mut last) = times.next() else { return };
    let mut delta = i128::from(last) - i128::from(first);
    let compact = i64::try_from(delta);
    w.write_bit(compact.is_err());
    match compact {
        Ok(value) => w.write_zigzag(value),
        Err(_) => w.write_bits(last as u64, 64),
    }
    for timestamp in times {
        let next = i128::from(timestamp) - i128::from(last);
        let diff = next - delta;
        let bucket = DOD.iter().position(|&(width, bias)| (0..(1_i128 << width)).contains(&(diff + bias)));
        match bucket {
            Some(index) => {
                let (width, bias) = DOD[index];
                w.write_bits((1 << (index + 1)) - 2, index as u8 + 1);
                w.write_bits((diff + bias) as u64, width);
            }
            None => {
                w.write_bits(0b1111, 4);
                w.write_bits(timestamp as u64, 64);
            }
        }
        last = timestamp;
        delta = next;
    }
}

fn decode_timestamps(r: &mut BitReader<'_>, count: usize) -> Result<Vec<MetricSample>> {
    let mut rows = vec![MetricSample::default(); count];
    let mut slots = rows.iter_mut();
    let Some(first) = slots.next() else { return Ok(rows) };
    first.ts = r.read_zigzag()?;
    let Some(second) = slots.next() else { return Ok(rows) };
    second.ts = match r.read_bit()? {
        true => r.read_bits(64)? as i64,
        false => first.ts.checked_add(r.read_zigzag()?).ok_or_else(|| anyhow!("timestamp overflow in TSDB chunk"))?,
    };
    let mut last = i128::from(second.ts);
    let mut delta = last - i128::from(first.ts);
    for row in slots {
        let mut index = 0;
        while index < DOD.len() && r.read_bit()? {
            index += 1;
        }
        row.ts = match DOD.get(index) {
            Some(&(width, bias)) => {
                delta += i128::from(r.read_bits(width)?) - bias;
                i64::try_from(last + delta).map_err(|_| match width {
                    0 => anyhow!("timestamp dod=0 overflow"),
                    bits => anyhow!("timestamp dod{bits} overflow"),
                })?
            }
            None => {
                let absolute = r.read_bits(64)? as i64;
                delta = i128::from(absolute) - last;
                absolute
            }
        };
        last = i128::from(row.ts);
    }
    Ok(rows)
}

#[derive(Clone, Copy)]
struct Window {
    leading: u8,
    trailing: u8,
}

impl Window {
    fn width(self) -> u8 {
        64 - self.leading - self.trailing
    }

    fn covers(self, next: Self) -> bool {
        self.leading <= next.leading && self.trailing <= next.trailing
    }
}

fn encode_floats(w: &mut BitWriter, samples: &[MetricSample], get: fn(&MetricSample) -> f64) {
    let mut values = samples.iter().map(|row| get(row).to_bits());
    let Some(mut previous) = values.next() else { return };
    w.write_bits(previous, 64);
    let mut active: Option<Window> = None;
    for value in values {
        let diff = std::mem::replace(&mut previous, value) ^ value;
        w.write_bit(diff != 0);
        if diff != 0 {
            let needed = Window {
                leading: (diff.leading_zeros() as u8).min(31),
                trailing: diff.trailing_zeros() as u8,
            };
            let reuse = active.filter(|window| window.covers(needed));
            w.write_bit(reuse.is_none());
            let window = reuse.unwrap_or_else(|| {
                w.write_bits(u64::from(needed.leading), 5);
                w.write_bits(u64::from(needed.width() - 1), 6);
                active = Some(needed);
                needed
            });
            w.write_bits(diff >> window.trailing, window.width());
        }
    }
}

type Column<T> = fn(&mut MetricSample) -> &mut T;

// Every value stream starts with a literal followed by change bits.
// Only a set bit consumes a payload: an XOR window or a signed delta.
fn decode_column<T: Copy>(
    r: &mut BitReader<'_>, rows: &mut [MetricSample], field: Column<T>,
    first: impl FnOnce(&mut BitReader<'_>) -> Result<T>,
    mut changed: impl FnMut(&mut BitReader<'_>, T) -> Result<T>,
) -> Result<()> {
    let Some((head, tail)) = rows.split_first_mut() else { return Ok(()) };
    let mut value = first(r)?;
    *field(head) = value;
    for row in tail {
        if r.read_bit()? {
            value = changed(r, value)?;
        }
        *field(row) = value;
    }
    Ok(())
}

fn decode_floats(r: &mut BitReader<'_>, rows: &mut [MetricSample], field: Column<f64>) -> Result<()> {
    let mut active = None;
    decode_column(r, rows, field, |bits| bits.read_bits(64).map(f64::from_bits), |bits, prior| {
        if bits.read_bit()? {
            let lead = bits.read_bits(5)? as u8;
            let sig = bits.read_bits(6)? as u8 + 1;
            if lead + sig > 64 {
                bail!("corrupt Gorilla float lead={lead} sig={sig}");
            }
            active = Some(Window { leading: lead, trailing: 64 - lead - sig });
        }
        let window = active.ok_or_else(|| anyhow!("corrupt Gorilla float window reference before initialization"))?;
        let xor = bits.read_bits(window.width())? << window.trailing;
        Ok(f64::from_bits(prior.to_bits() ^ xor))
    })
}

fn encode_ints(w: &mut BitWriter, samples: &[MetricSample], get: fn(&MetricSample) -> i64) {
    let mut values = samples.iter().map(get);
    let Some(mut previous) = values.next() else { return };
    w.write_zigzag(previous);
    for value in values {
        let delta = value.wrapping_sub(previous);
        w.write_bit(delta != 0);
        if delta != 0 {
            w.write_zigzag(delta);
        }
        previous = value;
    }
}

fn decode_ints(r: &mut BitReader<'_>, rows: &mut [MetricSample], field: Column<i64>) -> Result<()> {
    decode_column(r, rows, field, |bits| bits.read_zigzag(), |bits, prior| {
        Ok(prior.wrapping_add(bits.read_zigzag()?))
    })
}

// Wire order is independent of struct layout. Decode into the final rows so a
// chunk never needs a second copy of all columns in temporary vectors.
macro_rules! metric_columns {
    (floats: $($float:ident),+; ints: $($int:ident),+ $(,)?) => {
        /// The codec declaration owns both the row shape and the on-disk column
        /// order. Keep the timestamp stream separate from the two value streams.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct MetricSample {
            pub ts: i64,
            $(pub $float: f64,)+
            $(pub $int: i64,)+
        }

        impl MetricSample {
            fn write_columns(writer: &mut BitWriter, samples: &[Self]) {
                encode_timestamps(writer, samples);
                $(encode_floats(writer, samples, |s| s.$float);)+
                $(encode_ints(writer, samples, |s| s.$int);)+
            }

            fn read_columns(reader: &mut BitReader<'_>, count: usize) -> Result<Vec<Self>> {
                let mut rows = decode_timestamps(reader, count)?;
                $(decode_floats(reader, &mut rows, |row| &mut row.$float)?;)+
                $(decode_ints(reader, &mut rows, |row| &mut row.$int)?;)+
                Ok(rows)
            }
        }
    };
}

metric_columns! {
    floats: cpu, cpu_max, temp, cpu_steal;
    ints: mem_used, swap_used, disk_used, net_rx, net_tx, net_rx_max, net_tx_max,
          tcp, udp, procs, disk_read, disk_write,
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
    MetricSample::write_columns(&mut writer, samples);
    Ok(append_checksum(writer.finish()))
}

fn append_checksum(mut data: Vec<u8>) -> Vec<u8> {
    let digest = crate::crypto::sha256_bytes(&data);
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
            if crate::crypto::sha256_bytes(data)[..CHECKSUM_LEN] != *checksum {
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
    MetricSample::read_columns(&mut BitReader::new(&blob[7..]), count)
}

scenarios! {
    @check {
        zigzag_handles_extremes_cleanly {
            for v in [0i64, 1, -1, 60, -60, i64::MAX, i64::MIN, 1_700_000_000] {
                assert_eq!(zigzag_decode(zigzag_encode(v)), v);
            }
        }

        gorilla_tsdb_round_trips_60_minute_hour_compactly_and_losslessly {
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

        gorilla_tsdb_handles_single_sample_empty_and_extreme_values {
            let empty = encode_chunk(&[]).unwrap();
            assert!(decode_chunk(&empty).unwrap().is_empty());

            for diff in [-2048, -2047, -256, -255, -64, -63, 0, 64, 65, 256, 257, 2048, 2049] {
                let samples = [0, 60, 120 + diff].map(|ts| MetricSample { ts, ..MetricSample::default() });
                let encoded = encode_chunk(&samples).unwrap();
                assert_eq!(decode_chunk(&encoded).unwrap(), samples, "delta of delta {diff}");
            }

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
}
