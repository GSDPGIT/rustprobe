//! Telemetry records with identical fields and serialization order at both endpoints.

// Collection and validation must agree on the retained inventory sizes.
pub const MAX_CONTAINERS: usize = 32;
pub const MAX_DISKS: usize = 16_usize;
pub const MAX_GPUS: usize = 8;
pub const MAX_SMART: usize = 16;

// One policy for all sparse inspector records. The declaration order
// below is also the serialization order used by the existing clients.
macro_rules! records {
    ($($record:ident { $($(#[$attr:meta])* $field:ident => $ty:ty,)+ })+) => {
        $(
            #[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
            #[serde(default, rename_all = "snake_case")]
            pub struct $record {
                $($(#[$attr])* pub $field: $ty,)+
            }
        )+
    };
}

records! {
    RouteInfo {
        carrier => String,
        detail => String,
        line => String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtt_ms => Option<u32>,
    }
    ServiceStatus {
        detail => String,
        kind => String,
        name => String,
        ok => bool,
        target => String,
    }
    UnlockInfo {
        region => String,
        service => String,
        status => String,
    }
}

scenarios! {
    @check {
        sparse_reports_keep_defaults_and_wire_order {
            let records: (RouteInfo, ServiceStatus, UnlockInfo) =
                serde_json::from_str(r#"[{"line":"CN2"},{"ok":true},{"region":"HK"}]"#)?;
            let expected = concat!(
                r#"[{"carrier":"","detail":"","line":"CN2"},"#,
                r#"{"detail":"","kind":"","name":"","ok":true,"target":""},"#,
                r#"{"region":"HK","service":"","status":""}]"#
            );
            assert_eq!(serde_json::to_string(&records)?, expected);
        }
    }
}
