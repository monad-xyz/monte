//! Serde for raw on-chain amounts as decimal strings. They are `u128`, past
//! what a JSON number holds exactly, and a JSON reader that goes through
//! `serde_json::Value` would turn them into rounded floats.

use serde::{Deserialize, Deserializer, Serializer, de::Error};

pub fn serialize<S: Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u128, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(D::Error::custom)
}

pub mod option {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        value: &Option<u128>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.collect_str(value),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u128>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|value| value.parse().map_err(D::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Amounts {
        #[serde(with = "super")]
        raw: u128,
        #[serde(with = "super::option")]
        maybe: Option<u128>,
    }

    /// Pinned here because the live stream round-trip test cannot catch a
    /// lost string: a dependency turns on serde_json's `arbitrary_precision`
    /// for the whole workspace build, so numbers survive there, but not in a
    /// binary built without that dependency.
    #[test]
    fn raw_amounts_serialize_as_exact_decimal_strings() {
        let amounts = Amounts {
            raw: 2_500_000_000_000_000_000_001,
            maybe: Some(u128::MAX),
        };
        let value = serde_json::to_value(&amounts).unwrap();
        assert_eq!(
            value,
            json!({
                "raw": "2500000000000000000001",
                "maybe": "340282366920938463463374607431768211455",
            })
        );
        assert_eq!(serde_json::from_value::<Amounts>(value).unwrap(), amounts);

        let none = Amounts {
            raw: 0,
            maybe: None,
        };
        let value = serde_json::to_value(&none).unwrap();
        assert_eq!(value["maybe"], json!(null));
        assert_eq!(serde_json::from_value::<Amounts>(value).unwrap(), none);
    }
}
