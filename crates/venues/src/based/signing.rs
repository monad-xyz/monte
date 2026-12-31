//! Request signing for Based API (HMAC-SHA256 and Ed25519).
//!
//! Based API uses Binance's exact signing specification (`docs.based.trade/authentication`),
//! so we reuse [`crate::binance::signing::BinanceSigner`] directly and pin it
//! against Based's published worked test vectors.

pub(crate) use crate::binance::signing::BinanceSigner as BasedSigner;

#[cfg(test)]
mod tests {
    use super::BasedSigner;

    /// Official Based API worked HMAC-SHA256 vector from `docs.based.trade/authentication`
    /// (`apps/docs/src/content/signing.ts`).
    #[test]
    fn hmac_matches_based_official_vector() {
        let signer = BasedSigner::new(
            "wLf0dv3OFCLLFyWuc4bTYNChHZfrN991ctHODYLt9G4vRW7aAP1u3CvmlPAgyEpj".into(),
            "7znXSMC5I1S6JEpy0DNkrfWp5iBCUeJCs5OOAuttBKnVAja0IIoJBDqIjVfHHwzb".into(),
        )
        .unwrap();
        let query = "symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTC&quantity=0.002&price=67250.0&recvWindow=5000&timestamp=1793585071728";
        assert_eq!(
            signer.sign_payload(query),
            "1e33e89bd4ff68df905e4b2c87b57e7f1bc334f8970d64ff7c85b4b96d13d1d7"
        );
        let split_total = "symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTCquantity=0.002&price=67250.0&recvWindow=5000&timestamp=1793585071728";
        assert_eq!(
            signer.sign_payload(split_total),
            "317be0e2bd4adbf2d605c3df3bd0203ea2a0a963942e0ff98dd1230096ced64e"
        );
    }

    /// Official Based API worked Ed25519 PKCS#8 PEM vector from `docs.based.trade/authentication`.
    #[test]
    fn ed25519_matches_based_official_vector() {
        let pem = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIJHskeYRkvmtZX2oKofW/GEhMV0tiTZKMyuQS/SIe/J+\n-----END PRIVATE KEY-----\n";
        let signer = BasedSigner::new(
            "OomYZFfqE4qDPxikzasktZNMQjumtc2BbJZ4lfuXN856BwH2w3wqrGguWw0wWDQO".into(),
            pem.into(),
        )
        .unwrap();
        let query = "symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTC&quantity=0.002&price=67250.0&recvWindow=5000&timestamp=1793585071728";
        assert_eq!(
            signer.sign_payload(query),
            "K6ltASdXiM8BgefjcXUaxNfIgfrRFkAr+B5x7MJW6B6V6Pgg1qMxHmKX4AJSCFUS0HRBj1y0nzeQyaTzAQkiBg=="
        );
        // Verify percent-encoding of '+', '/', '=' in REST query strings.
        let signed = signer.signed_query(
            &[
                ("symbol", "BTCUSDT".into()),
                ("side", "BUY".into()),
                ("type", "LIMIT".into()),
                ("timeInForce", "GTC".into()),
                ("quantity", "0.002".into()),
                ("price", "67250.0".into()),
                ("recvWindow", "5000".into()),
            ],
            1_793_585_071_728,
        );
        assert!(signed.ends_with(
            "&signature=K6ltASdXiM8BgefjcXUaxNfIgfrRFkAr%2BB5x7MJW6B6V6Pgg1qMxHmKX4AJSCFUS0HRBj1y0nzeQyaTzAQkiBg%3D%3D"
        ));
    }
}
