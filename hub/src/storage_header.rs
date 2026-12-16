//! Disk identifiers consist of a two-byte family, a two-byte kind and a version.
//! Readers accept both families. Writers always use the RustProbe family.
//! Never rewrite old input before checking its checksum or authenticated data.

pub(super) fn version(header: &[u8], kind: &[u8; 2]) -> Option<u8> {
    if header.len() != 5 || !matches!(&header[..2], b"RP" | b"LP") || &header[2..4] != kind {
        return None;
    }
    match header[4] {
        b'1' => Some(1),
        b'2' => Some(2),
        _ => None,
    }
}

scenarios!(@group check {
    accepts_known_formats_only {
        assert_eq!(version(b"RPBK2", b"BK"), Some(2));
        assert_eq!(version(b"RPTS1", b"TS"), Some(1));
        assert_eq!(version(b"RPTS1", b"BK"), None);
        assert_eq!(version(b"XXBK2", b"BK"), None);
        assert_eq!(version(b"RPBK3", b"BK"), None);
        assert_eq!(version(b"RP", b"BK"), None);
    }
});
