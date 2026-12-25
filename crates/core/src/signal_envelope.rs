//! Wire envelope types published by `monte_signal_runner` (`signal.<group>.<name>`).
//!
//! Shared between the publisher (`monte-runtime`) and lightweight external
//! subscribers that depend only on `monte-core`.

use crate::SignalId;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Current wire schema version emitted by `monte_signal_runner`.
pub const SIGNAL_ENVELOPE_SCHEMA_VERSION: u32 = 1;

/// Serialized signal value inside [`SignalEnvelope`].
#[derive(Clone, Debug, PartialEq)]
pub enum SignalOutputValue {
    Number(f64),
    Integer(i128),
    Text(String),
}

impl SignalOutputValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            Self::Integer(v) => Some(*v as f64),
            Self::Text(_) => None,
        }
    }
}

impl Serialize for SignalOutputValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Number(v) => serializer.serialize_f64(*v),
            Self::Integer(v) => serializer.serialize_i128(*v),
            Self::Text(v) => serializer.serialize_str(v),
        }
    }
}

impl<'de> Deserialize<'de> for SignalOutputValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Deserialize via `serde_json::Value` so numbers decode identically
        // whether or not `serde_json/arbitrary_precision` is enabled in the
        // workspace feature set.
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Number(num) => {
                if let Some(v) = num.as_i64() {
                    Ok(Self::Integer(i128::from(v)))
                } else if let Some(v) = num.as_u64() {
                    Ok(Self::Integer(i128::from(v)))
                } else if let Ok(v) = num.to_string().parse::<i128>() {
                    Ok(Self::Integer(v))
                } else if let Some(v) = num.as_f64().filter(|v| v.is_finite()) {
                    Ok(Self::Number(v))
                } else {
                    Err(de::Error::custom("signal output number must be finite"))
                }
            }
            serde_json::Value::String(text) => Ok(Self::Text(text)),
            other => Err(de::Error::custom(format!(
                "expected signal output number or string, got {other}"
            ))),
        }
    }
}

/// JSON output envelope emitted for each named signal output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalEnvelope {
    pub schema_version: u32,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub group: String,
    pub name: String,
    pub signal_id: SignalId,
    #[serde(default)]
    pub value: Option<SignalOutputValue>,
    pub valid: bool,
    #[serde(default)]
    pub event_ts_ns: u64,
    #[serde(default)]
    pub received_ts_ns: u64,
    #[serde(default)]
    pub published_ts_ns: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_envelope_round_trips_all_value_variants() {
        for (value, expected_f64) in [
            (Some(SignalOutputValue::Number(42.25)), Some(42.25)),
            (Some(SignalOutputValue::Integer(-7)), Some(-7.0)),
            (
                Some(SignalOutputValue::Text("regime_high".to_owned())),
                None,
            ),
            (None, None),
        ] {
            let envelope = SignalEnvelope {
                schema_version: SIGNAL_ENVELOPE_SCHEMA_VERSION,
                session_id: "sr-1".to_owned(),
                sequence: 9,
                group: "fair_values".to_owned(),
                name: "mon_usd".to_owned(),
                signal_id: SignalId::from("Midpoint:cb"),
                value: value.clone(),
                valid: value.is_some(),
                event_ts_ns: 1_000,
                received_ts_ns: 1_001,
                published_ts_ns: 1_002,
            };
            let json = serde_json::to_string(&envelope).unwrap();
            let decoded: SignalEnvelope = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, envelope);
            assert_eq!(
                decoded.value.as_ref().and_then(SignalOutputValue::as_f64),
                expected_f64
            );
        }
    }

    #[test]
    fn signal_envelope_deserializes_minimal_payload_with_defaults() {
        let raw = r#"{
            "schema_version": 1,
            "group": "rates",
            "name": "wmon_usdc",
            "signal_id": "Midpoint:cb",
            "value": 0.051,
            "valid": true
        }"#;
        let decoded: SignalEnvelope = serde_json::from_str(raw).unwrap();
        assert_eq!(decoded.session_id, "");
        assert_eq!(decoded.sequence, 0);
        assert_eq!(decoded.event_ts_ns, 0);
        assert_eq!(decoded.value, Some(SignalOutputValue::Number(0.051)));
    }
}
