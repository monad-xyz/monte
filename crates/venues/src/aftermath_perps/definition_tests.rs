use super::*;
use serde_json::json;
use std::collections::BTreeSet;

const BTC: &str = "0x05b5c3bea84c4b8f33cf592d899008336dcbae8c9c6c75b2f8e7b8f7878744c1";
const WTI: &str = "0xdd5a6622612d131f90b114ba5f8c84e3ed75b4b40e9de8479a875e228940bcf6";
const USDC: &str = "0xdba34672e30cb065b1f93e3ab55318768fd6fef66c15942c9f7cb846e2f900e7::usdc::USDC";

/// The BTC market's clearing house object as mainnet served it over GraphQL
/// on 2026-12-08, trimmed to the parts of `market_params` and the order book
/// that show its shape. Integers are strings, as the node writes them.
fn btc_clearing_house() -> MoveObject {
    MoveObject {
        move_type: format!("{CLEARING_HOUSE_TYPE}<{USDC}>"),
        contents: json!({
            "id": BTC,
            "version": "2",
            "paused": "0",
            "market_params": {
                "core_params": {
                    "base_storage_id": "0",
                    "collateral_storage_id": "1",
                    "base_source_id": "4",
                    "collateral_source_id": "1",
                    "base_pfs_tolerance": "15000",
                    "collateral_pfs_tolerance": "30000",
                    "lot_size": "1",
                    "tick_size": "1000000",
                    "scaling_factor": "1000000000000",
                    "collateral_haircut": "0",
                    "margin_ratio_initial": "40000000000000000",
                    "margin_ratio_maintenance": "25000000000000000"
                },
                "fees_params": {
                    "maker_fee": "115792089237316195423570985008687907853269984665640564039457583957913129639936",
                    "taker_fee": "450000000000000"
                },
                "limits_params": {
                    "min_order_usd_value": "1000000000000000000",
                    "max_pending_orders": "80"
                }
            },
            "orderbook": {
                "id": "0xefc75c09c6ece95b6f90a939568268913c810f5e759d878064f0ca38c446c8d1",
                "counter": "68995924",
                "best_ask_price": "47529085000000",
                "best_bid_price": "47499651000000"
            }
        }),
    }
}

/// The BTC market's `CreatedClearingHouse` event as mainnet served it, less
/// its funding and TWAP periods. The collateral type has no `0x` here.
fn btc_created() -> Value {
    json!({
        "ch_id": BTC,
        "collateral": "dba34672e30cb065b1f93e3ab55318768fd6fef66c15942c9f7cb846e2f900e7::usdc::USDC",
        "coin_decimals": "6",
        "margin_ratio_initial": "50000000000000000",
        "margin_ratio_maintenance": "25000000000000000",
        "base_storage_id": "0",
        "base_source_id": "1",
        "collateral_storage_id": "1",
        "collateral_source_id": "1",
        "maker_fee": "115792089237316195423570985008687907853269984665640564039457583957913129639936",
        "taker_fee": "450000000000000",
        "liquidation_fee": "5000000000000000",
        "insurance_fund_fee": "500000000000000",
        "lot_size": "1",
        "tick_size": "1000000"
    })
}

/// The WTI market's creation, whose lot and tick differ from BTC's.
fn wti_created() -> Value {
    json!({
        "ch_id": WTI,
        "collateral": "dba34672e30cb065b1f93e3ab55318768fd6fef66c15942c9f7cb846e2f900e7::usdc::USDC",
        "coin_decimals": "6",
        "lot_size": "10000",
        "tick_size": "10000"
    })
}

/// Recorded answers, served the way a node and the venue's API would.
#[derive(Default)]
struct Recorded {
    object: Option<MoveObject>,
    created: Option<Value>,
    symbol: Option<String>,
    fails: Option<String>,
}

impl Recorded {
    fn btc() -> Self {
        Self {
            object: Some(btc_clearing_house()),
            created: Some(btc_created()),
            symbol: Some("BTCUSD".to_owned()),
            fails: None,
        }
    }
}

impl MarketSource for Recorded {
    async fn clearing_house(&self, clearing_house_id: &str) -> Result<Option<MoveObject>, String> {
        assert_eq!(clearing_house_id, BTC);
        match &self.fails {
            Some(error) => Err(error.clone()),
            None => Ok(self.object.clone()),
        }
    }

    async fn created_clearing_house(
        &self,
        clearing_house_id: &str,
    ) -> Result<Option<Value>, String> {
        assert_eq!(clearing_house_id, BTC);
        Ok(self.created.clone())
    }

    async fn market_symbol(&self, clearing_house_id: &str) -> Result<Option<String>, String> {
        assert_eq!(clearing_house_id, BTC);
        Ok(self.symbol.clone())
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

fn usdc_market(lot_size: u64, tick_size: u64) -> ClearingHouse {
    ClearingHouse {
        collateral_coin_type: USDC.to_owned(),
        lot_size,
        tick_size,
    }
}

fn usdc_creation(clearing_house_id: &str) -> CreatedClearingHouse {
    CreatedClearingHouse {
        clearing_house_id: clearing_house_id.to_owned(),
        collateral_coin_type: USDC.to_owned(),
        collateral_decimals: 6,
        lot_size: 1,
        tick_size: 1,
    }
}

/// Every market the venue listed on 2026-12-08, all USDC-collateralised: its
/// clearing house object ID, the symbol the venue lists it under, and the
/// instrument ID the rule gives it. No market was recorded before the rule
/// existed, so these are the names recordings start from; a rule change that
/// moves one renames a market.
const LISTED_MARKETS: &[(&str, &str, &str)] = &[
    (
        "0xaa1c80e65f738cf2b41063f5f9982565fa79668308cf534245a09398e82017dd",
        "AAPLUSD",
        "AFPERPS.AAPLUSDCP",
    ),
    (
        "0x8d7bfd380f89e0998a0d71cf46615948f4f2fab3d3904fe8a522c50a8cb0f3df",
        "AMCUSD",
        "AFPERPS.AMCUSDCP",
    ),
    (
        "0xe35c3bd7ac6356356abea8bc8da44050aeec42baf6db700794f1f22a0358faf0",
        "AMDUSD",
        "AFPERPS.AMDUSDCP",
    ),
    (
        "0xce0e949fa3f3f648e89eb17d82c85c40770a5d2556bc29c43e0204dfb12d5dc8",
        "ANTUSD",
        "AFPERPS.ANTUSDCP",
    ),
    (
        "0x1c39f65343f36c2dcdd8a2b386d5f77fa29a14d856762200cdd1dabeb7583036",
        "AVAXUSD",
        "AFPERPS.AVAXUSDCP",
    ),
    (
        "0x0ca0a3947a50b718635db1b0c2547996fd24cb2323a117920275e6fea658628c",
        "BATUSD",
        "AFPERPS.BATUSDCP",
    ),
    (
        "0x3e713fcb5ff5d3488bc5a6056299d0ac96b5e743c36ddd11b406007c567d2391",
        "BNBUSD",
        "AFPERPS.BNBUSDCP",
    ),
    (
        "0x72646014195107e559ad20728db756ebe384fcd6868f4f1965ab6d97edd9f0c3",
        "BOCUSD",
        "AFPERPS.BOCUSDCP",
    ),
    (
        "0x874d44f101370e55973a6e09810dfaae7a41bc05f144c5308076010458842b1d",
        "BPUSD",
        "AFPERPS.BPUSDCP",
    ),
    (
        "0x65f2c4a8f6b96a48d91fff678783decb0d8e28dec9a722f05a78f5601f2c4f76",
        "BRENTUSD",
        "AFPERPS.BRENTUSDCP",
    ),
    (
        "0x05b5c3bea84c4b8f33cf592d899008336dcbae8c9c6c75b2f8e7b8f7878744c1",
        "BTCUSD",
        "AFPERPS.BTCUSDCP",
    ),
    (
        "0x1165344c489ab4a4220b82b14fe5ab7c830bff20d8c6eb48d280664715053293",
        "BYDUSD",
        "AFPERPS.BYDUSDCP",
    ),
    (
        "0x90df6a2acc9df2edb7316822621f06c6dc5ba5329f59166baa92c9b19fce1199",
        "CARDSUSD",
        "AFPERPS.CARDSUSDCP",
    ),
    (
        "0xae22c4a5db6aa02c3417951c12726ff3a96d249550957e2e54cd7c4da7f2be16",
        "CBRSUSD",
        "AFPERPS.CBRSUSDCP",
    ),
    (
        "0x61b9b2d8c85a5d42e542f0b90749b8737d93b1e4b5cd25f50e480b26613e4e56",
        "CHIPUSD",
        "AFPERPS.CHIPUSDCP",
    ),
    (
        "0x32f98b070c9b33703319e35f3c54c8f79bb30727ffa317afde1d6d7cfbaf50ff",
        "COSTUSD",
        "AFPERPS.COSTUSDCP",
    ),
    (
        "0x1b1ce878827314011ed1081431de037eb620b5eb18532f08a77c8226fe33b91a",
        "CRCLUSD",
        "AFPERPS.CRCLUSDCP",
    ),
    (
        "0x9c59d4b2351eebeafcf6f97e369bca387706dc4a807180c3c533be18a59d7584",
        "CRVUSD",
        "AFPERPS.CRVUSDCP",
    ),
    (
        "0xdc19f381028e5276d0a8db7403773e7a0e6610557c6c00e6c8a79fb969bd0ef2",
        "CYPHUSD",
        "AFPERPS.CYPHUSDCP",
    ),
    (
        "0xc949a549f5e30de01994ceda1ad4cd110c06d3e19de0755338ef242f42aefe64",
        "DATAUSD",
        "AFPERPS.DATAUSDCP",
    ),
    (
        "0x7cc9607c8e53445ba6f191f194042cead10851d90d3f084be87c33370ea231bd",
        "DOGEUSD",
        "AFPERPS.DOGEUSDCP",
    ),
    (
        "0x143b0900a15a11af9764119ea7b72a25756484a60ad21024ed79325231ed7a9c",
        "DRAMUSD",
        "AFPERPS.DRAMUSDCP",
    ),
    (
        "0x69f182c8d2cf3e128fe6073242e9ad62af57e71ca3069647b496399cf30ae0db",
        "ETHUSD",
        "AFPERPS.ETHUSDCP",
    ),
    (
        "0xad3aba072be413d3fc6acc18547c93cb5bc76f313d45d720622df632223da827",
        "EURUSD",
        "AFPERPS.EURUSDCP",
    ),
    (
        "0x10f5109020d8d4dca93cc606aac4b64eb9217fc7dc3b186a50dc2583efb28d55",
        "FLNCUSD",
        "AFPERPS.FLNCUSDCP",
    ),
    (
        "0xaee69c3147cc4bef0563e00e2bd416c6441c089a580a11b13e8d8dad7f4f9689",
        "FLUIDUSD",
        "AFPERPS.FLUIDUSDCP",
    ),
    (
        "0x3071216e5e9c07a4cebd3b3d3b9789ef76da44a8cfd2928292fd9f16dc7ce502",
        "GOOGLUSD",
        "AFPERPS.GOOGLUSDCP",
    ),
    (
        "0xe8d73d22767425728a3a865e0794537ccfccdeb64019bf375efcae3c3d848c76",
        "GRAMUSD",
        "AFPERPS.GRAMUSDCP",
    ),
    (
        "0x98accf0e005744bebabb894f17972ab0b2ae0b415452f31a1ba7e4548edba43c",
        "HYPEUSD",
        "AFPERPS.HYPEUSDCP",
    ),
    (
        "0x283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb",
        "INDIA50USD",
        "AFPERPS.INDIA50USDCP",
    ),
    (
        "0xabc5065cf350f65da0c7b9245db4ed5f14ffa0119f950c2a6dcd8c3839c80ce3",
        "INTCUSD",
        "AFPERPS.INTCUSDCP",
    ),
    (
        "0x61f153479d0c5b470bcd310f2fea87be17c632a69208be56838d026768904b56",
        "IONQUSD",
        "AFPERPS.IONQUSDCP",
    ),
    (
        "0x164773ec0aa7a04f0882800a36cd7f8bdbd8f1d850bfdc6e82fa0fd923b178ad",
        "IOVAUSD",
        "AFPERPS.IOVAUSDCP",
    ),
    (
        "0xa74d702e55469cf203898a12f916d9facb0e2d8ac25469b07f7170cbacfaed83",
        "JP225USD",
        "AFPERPS.JP225USDCP",
    ),
    (
        "0x4d64315dc9267071d794a7fb021d78f62893d4dd60c5e5b3cd87f76ee7a3a7a0",
        "KNTQUSD",
        "AFPERPS.KNTQUSDCP",
    ),
    (
        "0xaf05d15914cb472638b0fd4e2016e42e3fbbf6e5c6759b31361267050583a902",
        "KR200USD",
        "AFPERPS.KR200USDCP",
    ),
    (
        "0x22d10a38c2979eca507a0b1611493a9be0f55140ca8ca4e359ace122b930e818",
        "LINKUSD",
        "AFPERPS.LINKUSDCP",
    ),
    (
        "0x057643bb31a32339169e16671b43178df4a727d1bb18f1cd269ab33126d0eeaf",
        "LITUSD",
        "AFPERPS.LITUSDCP",
    ),
    (
        "0x7b302ca4ed5a96654612fd94363a925f7c71dfa9678d4ab4e10ae8825941a5c0",
        "LLYUSD",
        "AFPERPS.LLYUSDCP",
    ),
    (
        "0xb8ffae4267ee113ff85b0c6c2fcd06a12add86d4ce8d4fd208443985068b7230",
        "LTCUSD",
        "AFPERPS.LTCUSDCP",
    ),
    (
        "0x5f3f15a86700bb14be62dcff0924e6e0d974e5d831f0e0bc4c5852a977f14204",
        "METAUSD",
        "AFPERPS.METAUSDCP",
    ),
    (
        "0xa4cd7737ad09d4e6c8377b7efa88258ef13d5ded76021579ae40418f4207dd23",
        "MONUSD",
        "AFPERPS.MONUSDCP",
    ),
    (
        "0xdc6c56990c660a57ac5f8a4f66238be7d09365dc181a79abdbe400c28a727305",
        "MRVLUSD",
        "AFPERPS.MRVLUSDCP",
    ),
    (
        "0x791bbd6bbb5a65932022b710034be4f8b95f1046ac5fcd0bb3a059a35ff84c62",
        "MUUSD",
        "AFPERPS.MUUSDCP",
    ),
    (
        "0x1c21fd339f3be212e38777e986ef61e89563e4d3f23bd406d748f102f5bb5a6e",
        "NBISUSD",
        "AFPERPS.NBISUSDCP",
    ),
    (
        "0xdd29105a713ea821f4237ae8dd36c29b6ad022234996c2323ccf2f6d12fd5e2b",
        "NEARUSD",
        "AFPERPS.NEARUSDCP",
    ),
    (
        "0xf0610906c07ebf3a6362afed4fb0081da75b383d56cb533963f44700246e0cd8",
        "NETUSD",
        "AFPERPS.NETUSDCP",
    ),
    (
        "0xe133b0886553267de7e4f63d03db9230974ce4c023e066c22ca15401675ee4af",
        "NINTENDOUSD",
        "AFPERPS.NINTENDOUSDCP",
    ),
    (
        "0x70519b6e514f78c266dec5f5406bc8ba953ee0941490181bcc7e31d6798999f8",
        "NVDAUSD",
        "AFPERPS.NVDAUSDCP",
    ),
    (
        "0x575c3276088966911becb41018c761c55b1406d94482c3b4b3fe00a0b0d60d1f",
        "ORBIOUSD",
        "AFPERPS.ORBIOUSDCP",
    ),
    (
        "0x09c4e8f3080dee8ed17f609a9ac27c5308a89cb0086f3428d6c2df0c036fc6ac",
        "PLTRUSD",
        "AFPERPS.PLTRUSDCP",
    ),
    (
        "0x73e04830108e17ddc64e194042b90a95a8fd8edd3cffc374cae886ebb605f8c9",
        "PRLUSD",
        "AFPERPS.PRLUSDCP",
    ),
    (
        "0xd75e8847ef3b3ad1da28c95f662fc1fea7178fee1eb565e7696e4f2147db9bb1",
        "PUMPUSD",
        "AFPERPS.PUMPUSDCP",
    ),
    (
        "0x1b9f29f4b12d8a3207105b1b8a146f961868bc06a31e71af0b8701e9733cea5a",
        "QNTUSD",
        "AFPERPS.QNTUSDCP",
    ),
    (
        "0xbb681b10f4578bb16a8b77c709d034bf4dcdb6ec8fb8dcc26d45f3d20270b10c",
        "SAMSUNGUSD",
        "AFPERPS.SAMSUNGUSDCP",
    ),
    (
        "0x7f0851f439cc49cbb21c6d1a3e6c58fc1fb9a5f4097e0886d33e9f13d3c541cf",
        "SHFLUSD",
        "AFPERPS.SHFLUSDCP",
    ),
    (
        "0xbd0f8cf1fb501f159a5fa928a8efe716940d5809de55a26e186facd6add63d66",
        "SKHYNIXUSD",
        "AFPERPS.SKHYNIXUSDCP",
    ),
    (
        "0x545fb14872be13856aeff4c4f6963f126d50fa220076989f927f0942462c655f",
        "SNDKUSD",
        "AFPERPS.SNDKUSDCP",
    ),
    (
        "0xa1554c90864911c12102de74dd547486b03b2695a5fa664bb3bba4cf64208718",
        "SOFIUSD",
        "AFPERPS.SOFIUSDCP",
    ),
    (
        "0x5072ccd95e6ff7bd724f89aa8b8dc58d31f09a93467ef7b694e9f24c50a1e49a",
        "SOLUSD",
        "AFPERPS.SOLUSDCP",
    ),
    (
        "0xa180d831d81d715775bb12ce3182cc81eb6a5ac12ec7b8535313d863fcdde28a",
        "SOXLUSD",
        "AFPERPS.SOXLUSDCP",
    ),
    (
        "0x41afd1d4f46a60052df0314a671f4853985441a300dbe9a02b9a665229ed41bd",
        "SOXSUSD",
        "AFPERPS.SOXSUSDCP",
    ),
    (
        "0x0d54c8e8d642d6c30412c48553628d9a91e2eb7e8f4e806bcb953c14cd1f5020",
        "SPCXUSD",
        "AFPERPS.SPCXUSDCP",
    ),
    (
        "0x3143caef37717672a280d4befddf4aa81176b10fa0e21f830f0979ebe1524712",
        "SPXUSD",
        "AFPERPS.SPXUSDCP",
    ),
    (
        "0x35fb3ffdf948c279aaad16d441c87a85cd0591946200f3af3c8f00b2bde9e739",
        "STRKUSD",
        "AFPERPS.STRKUSDCP",
    ),
    (
        "0xa97dacdd972a0414363290ec5752cb93ac47443c3e7710df145cc7f337575002",
        "SUIUSD",
        "AFPERPS.SUIUSDCP",
    ),
    (
        "0x5dd43224d7fbf4e726ecd03e4eb620094d7a37d356f85734714ebaceb08211ee",
        "TSLAUSD",
        "AFPERPS.TSLAUSDCP",
    ),
    (
        "0xf8d074c0c5b8c477eab7b521bf99bea70c5c3400cdbab506ea735ccbe8b72e5e",
        "TSMUSD",
        "AFPERPS.TSMUSDCP",
    ),
    (
        "0xe1c5f5c6b1c69bb83c3dc159db7e3f43417d733b8ffbd3aed5a348c2b3f2a1fe",
        "UNIUSD",
        "AFPERPS.UNIUSDCP",
    ),
    (
        "0xdc49c2af835c965733ae6e30d47c2ab36d27b3d5eb019e7f77f3972b332558e8",
        "US100USD",
        "AFPERPS.US100USDCP",
    ),
    (
        "0x82a38960815f6983bbc50160723dbe774a37b8b88962bc8661ae9d8c3890935e",
        "US500USD",
        "AFPERPS.US500USDCP",
    ),
    (
        "0xc380c2d26556e6f5781a0444545bb511e3e547e05cd0faee58878defccbb9c9c",
        "USDBRLUSD",
        "AFPERPS.USDBRLUSDCP",
    ),
    (
        "0xdb4935f2a4469eadca7a86a382288b919c495287202fae0db224e6555efe1e23",
        "USDJPYUSD",
        "AFPERPS.USDJPYUSDCP",
    ),
    (
        "0x4594379ab43bc408e0ea8f43bddb5d022df0ff6c70da07ca680beaa72adf1297",
        "USDKRWUSD",
        "AFPERPS.USDKRWUSDCP",
    ),
    (
        "0x9ad9c62f38d381a9a5b0570102739ee6fcf382b1a629cedd5953cfe0131c3975",
        "WLDUSD",
        "AFPERPS.WLDUSDCP",
    ),
    (
        "0xdd5a6622612d131f90b114ba5f8c84e3ed75b4b40e9de8479a875e228940bcf6",
        "WTIUSD",
        "AFPERPS.WTIUSDCP",
    ),
    (
        "0x38aca7076576e5f656e601ab34a55de2e66b7056a5652d16120671c7115b4057",
        "XAGUSD",
        "AFPERPS.XAGUSDCP",
    ),
    (
        "0xd57ae2c981c6fbf49870319ccfca4762721aaf6ea8ea7ce8fd038f74a552e664",
        "XAUTUSD",
        "AFPERPS.XAUTUSDCP",
    ),
    (
        "0x411cde5963e65c17ad49f419048e0d370a7cb56481f2323611179edec433445c",
        "XIAOMIUSD",
        "AFPERPS.XIAOMIUSDCP",
    ),
    (
        "0xd13bab9c243f73736708c2caa71ace65cc8445fb4f827f51b57feabfd9e64e83",
        "XLMUSD",
        "AFPERPS.XLMUSDCP",
    ),
    (
        "0xd29dd34e1414ceb557f90d16a7384df6fd5d444bc5941df71e025a0f1c640368",
        "XMRUSD",
        "AFPERPS.XMRUSDCP",
    ),
    (
        "0x59c1c2bf2ed158b14e283d4d4801a68a6038387e8f103d2b2279a55f1d53b8d3",
        "XRPUSD",
        "AFPERPS.XRPUSDCP",
    ),
    (
        "0x435987c9e1b8f61a4cdfa220751b3324ebf5a7bfd1250b25c79412a71a20392f",
        "ZECUSD",
        "AFPERPS.ZECUSDCP",
    ),
];

#[test]
fn the_naming_rule_pins_every_listed_market() {
    assert_eq!(LISTED_MARKETS.len(), 83);
    let mut names = BTreeSet::new();
    for (clearing_house_id, market_symbol, instrument) in LISTED_MARKETS {
        let definition = resolve(
            clearing_house_id,
            &usdc_market(1, 1),
            &usdc_creation(clearing_house_id),
            market_symbol,
        )
        .unwrap();
        assert_eq!(&definition.instrument, instrument, "{market_symbol}");
        assert_eq!(&definition.market_symbol, market_symbol);
        assert_eq!(&definition.clearing_house_id, clearing_house_id);
        // A perpetual's symbol, and only a perpetual's, ends in `P`.
        assert!(
            monte_core::is_perp_symbol(definition.symbol()),
            "{instrument}"
        );
        assert!(
            definition
                .symbol()
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "{instrument}"
        );
        assert!(names.insert(instrument), "{instrument} names two markets");
    }
}

#[test]
fn the_base_asset_is_the_symbol_less_its_index_currency() {
    assert_eq!(base_asset("BTCUSD"), Ok("BTC"));
    // A currency pair keeps its own `USD`; only the last one is the index's.
    assert_eq!(base_asset("USDJPYUSD"), Ok("USDJPY"));
    assert_eq!(base_asset("EURUSD"), Ok("EUR"));
    for uncovered in ["BTCEUR", "USD", "", "BTCUSDT", "btcusd"] {
        let error = base_asset(uncovered).unwrap_err();
        assert!(error.contains("naming rule"), "{uncovered}: {error}");
    }
}

#[test]
fn resolves_the_btc_market_from_recorded_answers() {
    let definition = block_on(fetch_definition(&Recorded::btc(), BTC)).unwrap();
    assert_eq!(
        definition,
        MarketDefinition {
            schema_version: 1,
            instrument: "AFPERPS.BTCUSDCP".to_owned(),
            clearing_house_id: BTC.to_owned(),
            kind: MarketKind::Perp,
            market_symbol: "BTCUSD".to_owned(),
            base: "BTC".to_owned(),
            quote: "USDC".to_owned(),
            collateral_coin_type: USDC.to_owned(),
            collateral_decimals: 6,
            price_decimals: 9,
            size_decimals: 9,
            lot_size: 1,
            tick_size: 1_000_000,
        }
    );
    assert_eq!(definition.symbol(), "BTCUSDCP");
    // The venue's API states the same grids as 1e-9 and 0.001.
    assert_eq!(definition.lot(), 1e-9);
    assert_eq!(definition.tick(), 0.001);
}

#[test]
fn the_definition_round_trips_through_its_header_json() {
    let definition = block_on(fetch_definition(&Recorded::btc(), BTC)).unwrap();
    let written = serde_json::to_value(&definition).unwrap();
    assert_eq!(
        written,
        json!({
            "schema_version": 1,
            "instrument": "AFPERPS.BTCUSDCP",
            "clearing_house_id": BTC,
            "kind": "perp",
            "market_symbol": "BTCUSD",
            "base": "BTC",
            "quote": "USDC",
            "collateral_coin_type": USDC,
            "collateral_decimals": 6,
            "price_decimals": 9,
            "size_decimals": 9,
            "lot_size": 1,
            "tick_size": 1_000_000,
        })
    );
    assert_eq!(
        serde_json::from_value::<MarketDefinition>(written.clone()).unwrap(),
        definition
    );
    // A reader refuses a field it does not know, as every definition's does.
    let mut unknown = written;
    unknown["status"] = json!("open");
    assert!(serde_json::from_value::<MarketDefinition>(unknown).is_err());
}

#[test]
fn reads_a_clearing_house_object() {
    assert_eq!(
        decode_clearing_house(&btc_clearing_house()),
        Ok(usdc_market(1, 1_000_000))
    );
    // A node may also write a small integer as a number.
    let mut numeric = btc_clearing_house();
    numeric.contents["market_params"]["core_params"]["lot_size"] = json!(100);
    assert_eq!(
        decode_clearing_house(&numeric),
        Ok(usdc_market(100, 1_000_000))
    );
}

#[test]
fn refuses_an_object_that_is_not_a_clearing_house() {
    let mut other = btc_clearing_house();
    other.move_type = format!("0x2::coin::Coin<{USDC}>");
    let error = decode_clearing_house(&other).unwrap_err();
    assert!(error.contains("not an Aftermath Perpetuals clearing house"));

    // Another package's type of the same name is not ours either.
    let mut imitation = btc_clearing_house();
    imitation.move_type = format!("0x2::clearing_house::ClearingHouse<{USDC}>");
    assert!(decode_clearing_house(&imitation).is_err());

    for field in ["lot_size", "tick_size"] {
        let mut missing = btc_clearing_house();
        missing.contents["market_params"]["core_params"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        let error = decode_clearing_house(&missing).unwrap_err();
        assert!(error.contains(field), "{error}");

        // A zero grid would make every size or price a multiple of it.
        let mut zero = btc_clearing_house();
        zero.contents["market_params"]["core_params"][field] = json!("0");
        let error = decode_clearing_house(&zero).unwrap_err();
        assert!(error.contains("is zero"), "{error}");
    }
}

#[test]
fn reads_a_created_clearing_house_event() {
    assert_eq!(
        decode_created_clearing_house(&btc_created()),
        Ok(CreatedClearingHouse {
            clearing_house_id: BTC.to_owned(),
            collateral_coin_type: USDC.to_owned(),
            collateral_decimals: 6,
            lot_size: 1,
            tick_size: 1_000_000,
        })
    );
    assert_eq!(
        decode_created_clearing_house(&wti_created()),
        Ok(CreatedClearingHouse {
            clearing_house_id: WTI.to_owned(),
            collateral_coin_type: USDC.to_owned(),
            collateral_decimals: 6,
            lot_size: 10_000,
            tick_size: 10_000,
        })
    );
    for field in [
        "ch_id",
        "collateral",
        "coin_decimals",
        "lot_size",
        "tick_size",
    ] {
        let mut missing = btc_created();
        missing.as_object_mut().unwrap().remove(field);
        let error = decode_created_clearing_house(&missing).unwrap_err();
        assert!(error.contains(field), "{error}");
    }
}

/// The object holds the grids in force; the event only the ones the market
/// was created with.
#[test]
fn the_lot_and_tick_in_force_come_from_the_object() {
    let mut source = Recorded::btc();
    let mut created = btc_created();
    created["lot_size"] = json!("7");
    created["tick_size"] = json!("9");
    source.created = Some(created);
    let definition = block_on(fetch_definition(&source, BTC)).unwrap();
    assert_eq!((definition.lot_size, definition.tick_size), (1, 1_000_000));
}

#[test]
fn refuses_a_market_a_source_does_not_know() {
    let no_object = Recorded {
        object: None,
        ..Recorded::btc()
    };
    let error = block_on(fetch_definition(&no_object, BTC)).unwrap_err();
    assert!(error.contains("lists no market"), "{error}");
    assert!(error.contains("no such object"), "{error}");

    let no_event = Recorded {
        created: None,
        ..Recorded::btc()
    };
    let error = block_on(fetch_definition(&no_event, BTC)).unwrap_err();
    assert!(error.contains("no CreatedClearingHouse event"), "{error}");

    let no_symbol = Recorded {
        symbol: None,
        ..Recorded::btc()
    };
    let error = block_on(fetch_definition(&no_symbol, BTC)).unwrap_err();
    assert!(error.contains("no symbol"), "{error}");

    // A source that could not be asked is an error of its own, not an
    // unlisted market.
    let unreachable = Recorded {
        fails: Some("node unreachable".to_owned()),
        ..Recorded::btc()
    };
    assert_eq!(
        block_on(fetch_definition(&unreachable, BTC)),
        Err("node unreachable".to_owned())
    );
}

#[test]
fn refuses_sources_that_disagree() {
    // Another market's creation event.
    let error = resolve(
        BTC,
        &usdc_market(1, 1_000_000),
        &decode_created_clearing_house(&wti_created()).unwrap(),
        "BTCUSD",
    )
    .unwrap_err();
    assert!(error.contains("event is for"), "{error}");

    // A collateral coin the object does not hold.
    let mut created = usdc_creation(BTC);
    created.collateral_coin_type = "0x2::sui::SUI".to_owned();
    let error = resolve(BTC, &usdc_market(1, 1_000_000), &created, "BTCUSD").unwrap_err();
    assert!(error.contains("was created with"), "{error}");

    // A symbol the rule does not cover.
    let error = resolve(
        BTC,
        &usdc_market(1, 1_000_000),
        &usdc_creation(BTC),
        "BTCEUR",
    )
    .unwrap_err();
    assert!(error.contains("naming rule"), "{error}");
}

#[test]
fn an_object_id_is_full_length_and_lowercase() {
    assert_eq!(normalize_object_id(BTC), Ok(BTC.to_owned()));
    assert_eq!(
        normalize_object_id(&BTC.to_ascii_uppercase().replace("0X", "0x")),
        Ok(BTC.to_owned())
    );
    for refused in ["0x2", "", &BTC[2..], "0xzz", &format!("{BTC}00")] {
        assert!(normalize_object_id(refused).is_err(), "{refused}");
    }
    // A host's spelling resolves to the canonical one.
    let shouted = BTC.to_ascii_uppercase().replace("0X", "0x");
    let definition = block_on(fetch_definition(&Recorded::btc(), &shouted)).unwrap();
    assert_eq!(definition.clearing_house_id, BTC);
}

#[test]
fn the_collateral_symbol_is_the_coin_types_name() {
    let mut market = usdc_market(1, 1);
    market.collateral_coin_type = "0x2::sui::SUI".to_owned();
    let mut created = usdc_creation(BTC);
    created.collateral_coin_type = "0x2::sui::SUI".to_owned();
    created.collateral_decimals = 9;
    let definition = resolve(BTC, &market, &created, "BTCUSD").unwrap();
    assert_eq!(definition.instrument, "AFPERPS.BTCSUIP");
    assert_eq!(definition.quote, "SUI");
    assert_eq!(definition.collateral_decimals, 9);
}
