//! Conversions between domain values and column values.

use serde::Serialize;
use serde::de::DeserializeOwned;
use trantor_domain::{TrantorError, TrantorResult};

/// The snake_case serde name of a unit enum variant (e.g. `RootState::NotScanned`
/// → `"not_scanned"`), matching the CHECK constraints in the migrations.
pub(crate) fn enum_str<T: Serialize>(value: &T) -> TrantorResult<String> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => Ok(s),
        Ok(other) => Err(TrantorError::internal(format!(
            "expected a unit enum, got {other}"
        ))),
        Err(e) => Err(TrantorError::internal(e.to_string())),
    }
}

/// Parse a column value written by [`enum_str`]. An unknown value means the
/// database was written by an incompatible build.
pub(crate) fn parse_enum<T: DeserializeOwned>(column: &str, s: &str) -> TrantorResult<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map_err(|_| TrantorError::storage(format!("unexpected value {s:?} in column {column}")))
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> TrantorResult<String> {
    serde_json::to_string(value).map_err(|e| TrantorError::internal(e.to_string()))
}

pub(crate) fn from_json<T: DeserializeOwned>(column: &str, s: &str) -> TrantorResult<T> {
    serde_json::from_str(s)
        .map_err(|e| TrantorError::storage(format!("invalid JSON in column {column}: {e}")))
}

/// Unsigned counters are stored as INTEGER (i64).
pub(crate) fn u64_col(v: u64) -> TrantorResult<i64> {
    i64::try_from(v).map_err(|_| {
        TrantorError::new(
            trantor_domain::ErrorKind::InvalidInput,
            format!("{v} exceeds i64"),
        )
    })
}

pub(crate) fn col_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trantor_domain::RootState;

    #[test]
    fn enums_round_trip_as_snake_case() {
        assert_eq!(
            enum_str(&RootState::NotScanned).expect("str"),
            "not_scanned"
        );
        let s: RootState = parse_enum("state", "offline").expect("parse");
        assert_eq!(s, RootState::Offline);
        assert!(parse_enum::<RootState>("state", "bogus").is_err());
    }

    #[test]
    fn hex_is_lowercase() {
        assert_eq!(hex(&[0xab, 0x01]), "ab01");
    }
}
