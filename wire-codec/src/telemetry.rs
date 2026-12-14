//! Telemetry records with identical fields and serialization order at both endpoints.

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct RouteInfo {
    pub carrier: String,
    pub detail: String,
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ServiceStatus {
    pub detail: String,
    pub kind: String,
    pub name: String,
    pub ok: bool,
    pub target: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct UnlockInfo {
    pub region: String,
    pub service: String,
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_reports_keep_defaults_and_wire_order() -> serde_json::Result<()> {
        let records: (RouteInfo, ServiceStatus, UnlockInfo) =
            serde_json::from_str(r#"[{"line":"CN2"},{"ok":true},{"region":"HK"}]"#)?;
        assert_eq!(
            serde_json::to_string(&records)?,
            concat!(
                r#"[{"carrier":"","detail":"","line":"CN2"},"#,
                r#"{"detail":"","kind":"","name":"","ok":true,"target":""},"#,
                r#"{"region":"HK","service":"","status":""}]"#
            )
        );
        Ok(())
    }
}
