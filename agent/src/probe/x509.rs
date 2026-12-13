//! Minimal ASN.1 DER X.509 certificate inspector for TLS expiry (`notAfter`)
//! and self-issued chain completeness checks without extra crate dependencies.

use std::time::{SystemTime, UNIX_EPOCH};

use rustls::pki_types::CertificateDer;

const TAG_INTEGER: u8 = 0x02;
const TAG_UTC_TIME: u8 = 0x17;
const TAG_GEN_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX_VERSION: u8 = 0xa0;
const SECS_PER_DAY: i64 = 86_400;

struct DerTlv<'a> {
    tag: u8,
    body: &'a [u8],
    tail: &'a [u8],
}

fn next_tlv(buf: &[u8]) -> Option<DerTlv<'_>> {
    let (&tag, after_tag) = buf.split_first()?;
    if tag & 0x1f == 0x1f {
        return None;
    }
    let (&len_head, after_len_head) = after_tag.split_first()?;
    let (body_len, payload) = if (len_head & 0x80) == 0 {
        (usize::from(len_head), after_len_head)
    } else {
        let octets = usize::from(len_head & 0x7f);
        if octets == 0 || octets > 4 || after_len_head.len() < octets {
            return None;
        }
        let (len_bytes, rest) = after_len_head.split_at(octets);
        let mut total = 0usize;
        for &b in len_bytes {
            total = (total << 8) | usize::from(b);
        }
        (total, rest)
    };
    if payload.len() < body_len {
        return None;
    }
    let (body, tail) = payload.split_at(body_len);
    Some(DerTlv { tag, body, tail })
}

fn expect_tlv(buf: &[u8], expected_tag: u8) -> Option<DerTlv<'_>> {
    let item = next_tlv(buf)?;
    (item.tag == expected_tag).then_some(item)
}

/// Steps into `TBSCertificate` and returns `(issuer, validity, subject)` raw slices.
fn walk_tbs_fields(der: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let cert = expect_tlv(der, TAG_SEQUENCE)?;
    let tbs = expect_tlv(cert.body, TAG_SEQUENCE)?;
    let first = next_tlv(tbs.body)?;
    let after_ver = if first.tag == TAG_CTX_VERSION { first.tail } else { tbs.body };
    let serial = expect_tlv(after_ver, TAG_INTEGER)?;
    let sig_alg = expect_tlv(serial.tail, TAG_SEQUENCE)?;
    let issuer = expect_tlv(sig_alg.tail, TAG_SEQUENCE)?;
    let validity = expect_tlv(issuer.tail, TAG_SEQUENCE)?;
    let subject = expect_tlv(validity.tail, TAG_SEQUENCE)?;
    Some((issuer.body, validity.body, subject.body))
}

pub fn peer_chain_complete(certs: &[CertificateDer<'_>]) -> bool {
    match certs {
        [] => false,
        [leaf] => cert_is_self_issued(leaf.as_ref()),
        _ => true,
    }
}

pub fn cert_is_self_issued(der: &[u8]) -> bool {
    walk_tbs_fields(der).is_some_and(|(issuer, _, subject)| !issuer.is_empty() && issuer == subject)
}

pub fn cert_remaining_days(der: &[u8]) -> Option<i64> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    cert_days_at(der, i64::try_from(secs).ok()?)
}

pub fn cert_days_at(der: &[u8], now_unix: i64) -> Option<i64> {
    let expiry = cert_not_after_unix(der)?;
    Some(expiry.saturating_sub(now_unix).div_euclid(SECS_PER_DAY))
}

pub fn cert_not_after_unix(der: &[u8]) -> Option<i64> {
    let (_, validity, _) = walk_tbs_fields(der)?;
    let not_before = next_tlv(validity)?;
    if not_before.tag != TAG_UTC_TIME && not_before.tag != TAG_GEN_TIME {
        return None;
    }
    let not_after = next_tlv(not_before.tail)?;
    parse_asn1_utc(not_after.tag, not_after.body)
}

pub(super) fn parse_asn1_utc(tag: u8, raw: &[u8]) -> Option<i64> {
    let no_z = raw.strip_suffix(b"Z")?;
    let whole = match no_z.iter().position(|&b| b == b'.') {
        Some(dot) if tag == TAG_GEN_TIME => no_z.get(..dot)?,
        Some(_) => return None,
        None => no_z,
    };

    let two_digits = |slice: &[u8]| -> Option<u32> {
        let [hi, lo] = <[u8; 2]>::try_from(slice).ok()?;
        if !hi.is_ascii_digit() || !lo.is_ascii_digit() {
            return None;
        }
        Some(u32::from(hi - b'0') * 10 + u32::from(lo - b'0'))
    };

    let (year, rem) = match tag {
        TAG_UTC_TIME => {
            let yy = i64::from(two_digits(whole.get(0..2)?)?);
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, whole.get(2..)?)
        }
        TAG_GEN_TIME => {
            let century = i64::from(two_digits(whole.get(0..2)?)?);
            let yy = i64::from(two_digits(whole.get(2..4)?)?);
            (century * 100 + yy, whole.get(4..)?)
        }
        _ => return None,
    };

    if rem.len() != 8 && rem.len() != 10 {
        return None;
    }
    let month = two_digits(rem.get(0..2)?)?;
    let day = two_digits(rem.get(2..4)?)?;
    let hour = two_digits(rem.get(4..6)?)?;
    let minute = two_digits(rem.get(6..8)?)?;
    let second = if rem.len() == 10 { two_digits(rem.get(8..10)?)? } else { 0 };

    if !(1..=12).contains(&month)
        || day == 0
        || day > month_days(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let epoch_days = civil_to_epoch_days(year, month, day);
    let day_secs = i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    epoch_days.checked_mul(SECS_PER_DAY)?.checked_add(day_secs)
}

fn month_days(year: i64, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => 0,
    }
}

fn civil_to_epoch_days(year: i64, month: u32, day: u32) -> i64 {
    let adj_year = year - i64::from(month <= 2);
    let era = adj_year.div_euclid(400);
    let yoe = (adj_year - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}
