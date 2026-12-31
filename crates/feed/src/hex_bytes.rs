//! Compact `"0x..."` hex serde helpers for fixed-size byte arrays (including
//! lengths > 32 such as Lighter's 40-byte Poseidon2 transaction hashes).

pub mod option {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<const N: usize, S: Serializer>(
        value: &Option<[u8; N]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => {
                let mut out = String::with_capacity(2 + N * 2);
                out.push_str("0x");
                for &b in bytes {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    out.push(HEX[(b >> 4) as usize] as char);
                    out.push(HEX[(b & 0x0f) as usize] as char);
                }
                serializer.serialize_str(&out)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, const N: usize, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<[u8; N]>, D::Error> {
        let raw = Option::<String>::deserialize(deserializer)?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let hex = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(&raw);
        let bytes = hex.as_bytes();
        if bytes.len() != N * 2 {
            return Err(de::Error::custom(format!(
                "expected {} hex chars for {N}-byte array, got {}",
                N * 2,
                bytes.len()
            )));
        }
        let mut out = [0u8; N];
        for (slot, chunk) in out.iter_mut().zip(bytes.chunks_exact(2)) {
            let hi = hex_nibble(chunk[0]).ok_or_else(|| de::Error::custom("invalid hex char"))?;
            let lo = hex_nibble(chunk[1]).ok_or_else(|| de::Error::custom("invalid hex char"))?;
            *slot = (hi << 4) | lo;
        }
        Ok(Some(out))
    }

    fn hex_nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
}
