//! Check external spellings before preserving them or deriving instrument IDs.
//! A valid symbol is still an untrusted label. It cannot establish token identity.

pub(crate) const MAX_BYTES: usize = 64;

/// Keep common separators (including the space in NYSE's "BRK B") and
/// Tether's ₮. Never echo rejected metadata into an error or log.
pub(crate) fn validate(venue: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_BYTES {
        return Err(format!(
            "{venue} symbol must contain 1 to {MAX_BYTES} bytes"
        ));
    }
    let is_letter_or_digit = |ch: char| ch.is_ascii_alphanumeric() || ch == '₮';
    if !value.starts_with(is_letter_or_digit)
        || !value.ends_with(is_letter_or_digit)
        || !value
            .chars()
            .all(|ch| is_letter_or_digit(ch) || matches!(ch, '.' | '-' | '_' | ' '))
    {
        return Err(format!(
            "{venue} symbol contains an unsupported character or separator"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_spellings_and_bounds_bytes() {
        for value in [
            "USD₮0",
            "cbBTC",
            "PT-sUSDE-28JAN2027",
            "SOL_v2",
            "BRK.B",
            "BRK B",
        ] {
            validate("TEST", value).unwrap();
        }
        validate("TEST", &"A".repeat(MAX_BYTES)).unwrap();
        assert!(validate("TEST", &"A".repeat(MAX_BYTES + 1)).is_err());
        assert!(validate("TEST", &"₮".repeat(MAX_BYTES / 3 + 1)).is_err());
    }

    #[test]
    fn rejects_invalid_labels_without_copying_them_into_errors() {
        for value in [
            "<ABC>",
            "A&B",
            "A'B",
            "A\"B",
            "A/B",
            "A\nB",
            "A\0B",
            "A\u{202e}B",
            "A\u{200b}B",
            " A",
            "-ABC",
            "ABC.",
            "=ABC",
            "ABC ",
        ] {
            let error = validate("TEST", value).unwrap_err();
            assert!(!error.contains(value));
        }
        assert!(validate("TEST", "").is_err());
    }
}
