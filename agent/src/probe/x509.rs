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
    let (&tag, input) = buf.split_first()?;
    (tag & 0x1f != 0x1f).then_some(())?;
    let (&head, bytes) = input.split_first()?;
    let (length, payload) = match head {
        0..=127 => (usize::from(head), bytes),
        0x81..=0x84 => {
            let (size, rest) = bytes.split_at_checked(usize::from(head & 0x7f))?;
            (size.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b)), rest)
        }
        _ => return Option::None,
    };
    let (body, tail) = payload.split_at_checked(length)?;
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

pub(super) fn peer_chain_complete(certs: &[CertificateDer<'_>]) -> bool {
    match certs {
        [] => false,
        [leaf] => cert_is_self_issued(leaf.as_ref()),
        [_, ..] => true,
    }
}

pub(super) fn cert_is_self_issued(der: &[u8]) -> bool {
    walk_tbs_fields(der).is_some_and(|(issuer, _, subject)| !issuer.is_empty() && issuer == subject)
}

pub(super) fn cert_remaining_days(der: &[u8]) -> Option<i64> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    cert_days_at(der, i64::try_from(secs).ok()?)
}

pub(super) fn cert_days_at(der: &[u8], now_unix: i64) -> Option<i64> {
    let expiry = cert_not_after_unix(der)?;
    Some(expiry.saturating_sub(now_unix).div_euclid(SECS_PER_DAY))
}

pub(super) fn cert_not_after_unix(der: &[u8]) -> Option<i64> {
    let (_, validity, _) = walk_tbs_fields(der)?;
    let not_before = next_tlv(validity)?;
    matches!(not_before.tag, TAG_UTC_TIME | TAG_GEN_TIME).then_some(())?;
    let not_after = next_tlv(not_before.tail)?;
    parse_asn1_utc(not_after.tag, not_after.body)
}

pub(super) fn parse_asn1_utc(tag: u8, raw: &[u8]) -> Option<i64> {
    let value = raw.strip_suffix(b"Z")?;
    let (year_bytes, fields) = match tag {
        TAG_UTC_TIME => value.split_at_checked(2)?,
        TAG_GEN_TIME => value.split(|&c| c == b'.').next()?.split_at_checked(4)?,
        _ => return Option::None,
    };
    let decimal = |digits: &[u8]| digits.iter().try_fold(0i64, |n, &d| {
        d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0'))
    });
    let year = match (tag, decimal(year_bytes)?) {
        (TAG_UTC_TIME, n @ 0..=49) => 2000 + n,
        (TAG_UTC_TIME, n) => 1900 + n,
        (_, n) => n,
    };
    let (pairs, remainder) = fields.as_chunks::<2>();
    let [month, day, hour, minute, tail @ ..] = pairs else { return None };
    let seconds = match (remainder, tail) {
        ([], []) => 0,
        ([], [pair]) => decimal(pair)?,
        _ => return Option::None,
    };
    let month = usize::try_from(decimal(month)?).ok()?;
    let day = decimal(day)?;
    let (hours, minutes) = (decimal(hour)?, decimal(minute)?);
    (hours < 24 && minutes < 60 && seconds <= 60).then_some(())?;

    // Cumulative month ends also validate day-of-month. ASN.1 years
    // are bounded to four digits; Euclidean division handles year 0000.
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let mut ends = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365];
    if leap {
        for offset in &mut ends[2..] {
            *offset += 1;
        }
    }
    let start = *ends.get(month.checked_sub(1)?)?;
    (1..=ends.get(month)? - start).contains(&day).then_some(())?;
    let prior = year - 1;
    let days = prior * 365 + prior.div_euclid(4) - prior.div_euclid(100) + prior.div_euclid(400);
    // 719162 days elapsed between 0001-01-01 and 1970-01-01.
    Some((days - 719_162 + start + day - 1) * SECS_PER_DAY + hours * 3600 + minutes * 60 + seconds)
}
