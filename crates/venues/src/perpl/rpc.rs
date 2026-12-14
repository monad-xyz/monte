//! Perpl's startup checks and log filter on the shared on-chain transport.

use super::abi::{read_u64, read_u128};
use super::definition::{
    ChainPerpetual, EXCHANGE_INFO_COLLATERAL_DECIMALS, GET_EXCHANGE_INFO, GET_PERPETUAL_INFO,
    PAUSED, decode_perpetual_info,
};
use super::events::{all_topics, others_topics};
use super::{PerplCall, PerplMarketParams, Result, error};
use crate::evm::abi::{address_word, encode_call, function_selector, uint_word};
use crate::evm::fees::FeeCaps;
use crate::evm::hex::parse_contract_address;
use crate::evm::transport::{
    JsonRpc, LogTopics, RPC_TIMEOUT, RpcTransport, RpcTransportConfig,
};
use crate::resting_at_startup::{RestingAtStartup, RestingOrders};
use monte_core::InstrumentId;
use std::time::Duration;

/// Perpl orders go through the shared on-chain transport.
pub type PerplRpcTransport = RpcTransport;

/// Private keys are supplied explicitly; this type deliberately has no Debug.
pub struct PerplRpcConfig {
    pub rpc_url: String,
    pub private_key_hex: String,
    pub exchange_address: String,
    /// The chain the exchange is deployed on; startup refuses an RPC serving
    /// another.
    pub chain_id: u64,
    pub fees: FeeCaps,
    pub pending_timeout: Duration,
}

/// What the exchange reports for perpetual `perp_id`, decoded as market
/// definitions decode it.
fn read_perpetual(rpc: &JsonRpc, exchange: &str, perp_id: u64) -> Result<ChainPerpetual> {
    let data = rpc.eth_call(
        exchange,
        &encode_call(GET_PERPETUAL_INFO, &[uint_word(u128::from(perp_id))]),
    )?;
    decode_perpetual_info(&data).map_err(|message| error(format!("Perpl {message}")))
}

/// The collateral token's decimals, from `getExchangeInfo`.
fn collateral_decimals(rpc: &JsonRpc, exchange: &str) -> Result<u32> {
    let data = rpc.eth_call(exchange, &encode_call(GET_EXCHANGE_INFO, &[]))?;
    let at = EXCHANGE_INFO_COLLATERAL_DECIMALS * 32;
    let word = data
        .get(at..at + 32)
        .ok_or_else(|| error("Perpl getExchangeInfo ABI mismatch"))?;
    u32::try_from(read_u64(word)?).map_err(|_| error("Perpl collateral decimals out of range"))
}

/// The exchange's minimum amounts, in collateral, for an order to post to the
/// book and to settle: `getMinimumPostCNS` and `getMinimumSettleCNS`. How
/// each applies depends on whether the order opens or closes a position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerplMinimumAmounts {
    pub post: f64,
    pub settle: f64,
}

impl PerplMinimumAmounts {
    /// Read them from the exchange at `exchange_address`. Read-only.
    pub fn fetch(
        rpc_url: &str,
        params: &PerplMarketParams,
        exchange_address: &str,
    ) -> Result<Self> {
        parse_contract_address(exchange_address)?;
        let rpc = JsonRpc::new(rpc_url, Some(RPC_TIMEOUT))?;
        let read = |signature: &str| -> Result<f64> {
            let data = rpc.eth_call(exchange_address, &encode_call(signature, &[]))?;
            let word = data
                .get(..32)
                .ok_or_else(|| error(format!("Perpl {signature} ABI mismatch")))?;
            Ok(params.collateral(read_u128(word)?))
        };
        Ok(Self {
            post: read("getMinimumPostCNS()")?,
            settle: read("getMinimumSettleCNS()")?,
        })
    }
}

impl PerplMarketParams {
    /// Read a perpetual's units from the exchange, so configuration cannot
    /// disagree with the chain. Read-only; needs no signing key. Checks
    /// `eth_chainId` against `chain_id` first so a mismatched RPC fails cleanly
    /// before any contract call. Refuses a perpetual whose asset is not the one
    /// `instrument` names (a listing version is not part of the name, as
    /// [`super::definition`] names it), which catches a market ID mapped to the
    /// wrong instrument.
    pub fn fetch(
        rpc_url: &str,
        chain_id: u64,
        exchange_address: &str,
        perp_id: u64,
        instrument: InstrumentId,
    ) -> Result<Self> {
        parse_contract_address(exchange_address)?;
        let rpc = JsonRpc::new(rpc_url, Some(RPC_TIMEOUT))?;
        rpc.ensure_chain_id("Perpl", chain_id)?;
        let perpetual = read_perpetual(&rpc, exchange_address, perp_id)?;
        let symbol = instrument
            .as_str()
            .split_once('.')
            .map_or("", |(_, symbol)| symbol);
        if perpetual.symbol.is_empty() || !names_perpetual(symbol, &perpetual.symbol) {
            return Err(error(format!(
                "Perpl market {perp_id} is {}, not {instrument}",
                if perpetual.symbol.is_empty() {
                    "not listed"
                } else {
                    &perpetual.symbol
                }
            )));
        }
        let params = Self {
            instrument,
            perp_id,
            price_decimals: perpetual.price_decimals,
            lot_decimals: perpetual.lot_decimals,
            collateral_decimals: collateral_decimals(&rpc, exchange_address)?,
        };
        params.validate()?;
        Ok(params)
    }
}

/// Whether instrument symbol `symbol` (`SOLAUSDP`) names the perpetual the
/// exchange calls `perpetual` (`SOL_v2`): its asset first, then `P`, with
/// the listing version dropped.
fn names_perpetual(symbol: &str, perpetual: &str) -> bool {
    let (base, _version) = super::definition::split_version(perpetual);
    let Ok(base) = crate::evm::market_definition::symbol_part("Perpl", base) else {
        return false;
    };
    symbol.starts_with(&base) && symbol.ends_with('P')
}

/// The exchange's account for an address, from `getAccountByAddr`: its ID,
/// the collateral its resting orders lock, and whether it is frozen.
struct ChainAccount {
    id: u64,
    locked_balance: u128,
    frozen: bool,
}

/// What `getAccountByAddr` reverts with for an address with no account.
const ACCOUNT_DOES_NOT_EXIST: &str = "AccountDoesNotExist(address)";

impl ChainAccount {
    /// `None` when the address has no account.
    fn read(rpc: &JsonRpc, exchange: &str, owner: &str) -> Result<Option<Self>> {
        let owner = parse_contract_address(owner)?;
        let call = encode_call("getAccountByAddr(address)", &[address_word(&owner)]);
        let data = match rpc.try_eth_call(exchange, &call)? {
            Ok(data) => data,
            Err(revert) if revert.starts_with(&function_selector(ACCOUNT_DOES_NOT_EXIST)) => {
                return Ok(None);
            }
            Err(revert) => {
                return Err(error(format!(
                    "Perpl getAccountByAddr reverted with 0x{}",
                    hex::encode(revert)
                )));
            }
        };
        if data.len() != 9 * 32 {
            return Err(error("Perpl getAccountByAddr ABI mismatch"));
        }
        let words: Vec<_> = data.chunks_exact(32).collect();
        Ok(Some(Self {
            id: read_u64(words[0])?,
            locked_balance: read_u128(words[2])?,
            frozen: read_u64(words[3])? != 0,
        }))
    }
}

/// Connect, then check the perpetual's units against `params` and the
/// signer's exchange account. Returns the transport and the account's ID.
///
/// Refuses an account that does not exist or is frozen. Does not create an
/// account, deposit, or submit any transaction; the orders it already rests
/// are cancelled afterwards, through [`RestingPerplOrders`].
pub(super) fn connect(
    config: PerplRpcConfig,
    params: &PerplMarketParams,
) -> Result<(PerplRpcTransport, u64)> {
    params.validate()?;
    let PerplRpcConfig {
        rpc_url,
        private_key_hex,
        exchange_address,
        chain_id,
        fees,
        pending_timeout,
    } = config;
    let transport = RpcTransport::connect(
        "Perpl",
        chain_id,
        RpcTransportConfig {
            rpc_url,
            private_key_hex,
            fees,
            pending_timeout,
        },
        exchange_address.clone(),
        |_| Ok(log_topics()),
    )?;
    let account_id = check_market_and_account(&transport, &exchange_address, params)?;
    Ok((transport, account_id))
}

/// A transport that watches `owner`'s account and sends nothing, for orders
/// Perpl's forwarder submits, after the same checks as [`connect`]. Returns
/// the transport and the account's ID.
pub(super) fn connect_watching(
    rpc_url: String,
    chain_id: u64,
    fees: FeeCaps,
    exchange_address: &str,
    owner: &str,
    params: &PerplMarketParams,
) -> Result<(PerplRpcTransport, u64)> {
    params.validate()?;
    let transport = RpcTransport::connect_watching(
        "Perpl",
        chain_id,
        rpc_url,
        fees,
        exchange_address.to_owned(),
        owner,
        |_| Ok(forwarded_log_topics()),
    )?;
    let account_id = check_market_and_account(&transport, exchange_address, params)?;
    Ok((transport, account_id))
}

/// Check the perpetual's units against `params` and the transport's
/// account, returning the account's ID.
fn check_market_and_account(
    transport: &RpcTransport,
    exchange_address: &str,
    params: &PerplMarketParams,
) -> Result<u64> {
    let exchange_address = exchange_address.to_owned();
    let perpetual = read_perpetual(transport.json_rpc(), &exchange_address, params.perp_id)?;
    if perpetual.price_decimals != params.price_decimals
        || perpetual.lot_decimals != params.lot_decimals
        || collateral_decimals(transport.json_rpc(), &exchange_address)?
            != params.collateral_decimals
    {
        return Err(error("Perpl market parameters differ from chain"));
    }
    if perpetual.status == PAUSED {
        return Err(error(format!("Perpl market {} is paused", params.perp_id)));
    }
    let account = ChainAccount::read(
        transport.json_rpc(),
        &exchange_address,
        &transport.address(),
    )?
    .filter(|account| account.id != 0)
    .ok_or_else(|| {
        error(format!(
            "{} has no Perpl account; create one and deposit collateral first",
            transport.address()
        ))
    })?;
    if account.frozen {
        return Err(error(format!("Perpl account {} is frozen", account.id)));
    }
    Ok(account.id)
}

/// Refuse an account whose collateral is still locked once its orders are
/// cancelled: order entry must start from an empty book, and a lock its order
/// locks do not explain is for an operator to look at.
pub(super) fn check_unlocked(transport: &RpcTransport, exchange: &str) -> Result<()> {
    let account = ChainAccount::read(transport.json_rpc(), exchange, &transport.address())?
        .ok_or_else(|| error("Perpl account disappeared during startup"))?;
    if account.locked_balance != 0 {
        return Err(error(format!(
            "Perpl account {} still has collateral locked after its startup cancels",
            account.id
        )));
    }
    Ok(())
}

/// Words in one `OrderLock` from `getOrderLocks`: its ID, the next and
/// previous lock, order type, lot, and the amount it locks.
const ORDER_LOCK_WORDS: usize = 6;
/// Words in the `Order` that `getOrder` returns, one per field.
const ORDER_WORDS: usize = 11;

/// One order the account rests on the strategy's perpetual. The lot is only
/// printed, so an operator can see what was cancelled.
#[derive(Debug)]
#[allow(dead_code)]
pub(super) struct RestingPerplOrder {
    order_id: u64,
    lot: u128,
}

/// The account's orders at startup or during a fatal sweep, found through its
/// order locks: one per resting order, on any perpetual, with no walk of the
/// book. A lock's ID is `perp_id << 16 | order_id`, which the exchange does not
/// document, so each decoded order is read back and must belong to this account
/// before it is cancelled. When `strict_other_markets` is true (at startup), an
/// order on another perpetual is reported so startup still refuses after
/// cancelling this perpetual; when false (fatal sweep), locks on other
/// perpetuals are ignored so the sweep never aborts before cancelling our own.
pub(super) struct RestingPerplOrders<'a> {
    pub(super) transport: &'a mut RpcTransport,
    pub(super) perp_id: u64,
    pub(super) account_id: u64,
    pub(super) leverage_hdths: u128,
    pub(super) sweep: bool,
    pub(super) strict_other_markets: bool,
}

impl RestingAtStartup for RestingPerplOrders<'_> {
    type Order = RestingPerplOrder;

    fn resting_orders(&mut self) -> Result<RestingOrders<RestingPerplOrder>> {
        let data = self.transport.eth_call(&encode_call(
            "getOrderLocks(uint256)",
            &[uint_word(u128::from(self.account_id))],
        ))?;
        let transport = &self.transport;
        orders_from_locks(
            &decode_order_locks(&data)?,
            self.perp_id,
            self.account_id,
            self.strict_other_markets,
            |perp_id, order_id| {
                transport.eth_call(&encode_call(
                    "getOrder(uint256,uint256)",
                    &[
                        uint_word(u128::from(perp_id)),
                        uint_word(u128::from(order_id)),
                    ],
                ))
            },
        )
    }

    fn cancel(&mut self, orders: &[RestingPerplOrder]) -> Result<()> {
        let calls = orders
            .iter()
            .map(|order| {
                let call = PerplCall::Cancel {
                    order_id: order.order_id,
                };
                // No request of this run shares the transaction, so its
                // description ID ties the log to nothing.
                (
                    call.encode(self.perp_id, 0, self.leverage_hdths),
                    call.gas_limit(),
                )
            })
            .collect();
        if self.sweep {
            self.transport.send_sweep_and_await_receipts(calls)
        } else {
            self.transport.send_and_await_receipts(calls)
        }
    }
}

/// The orders behind `locks`, each read back with `read_order(perp_id,
/// order_id)` and checked to be this account's. A lock whose order reads back
/// empty is skipped: the order filled or was cancelled between the two reads,
/// or the read reached a node that has applied that and the lock read one
/// that has not. Were the encoding wrong instead, the lock would never clear,
/// and [`check_unlocked`] still refuses the account.
fn orders_from_locks(
    locks: &[(u64, u128)],
    perp_id: u64,
    account_id: u64,
    strict_other_markets: bool,
    mut read_order: impl FnMut(u64, u64) -> Result<Vec<u8>>,
) -> Result<RestingOrders<RestingPerplOrder>> {
    let mut own = Vec::new();
    let mut other_market = None;
    for &(lock_id, lot) in locks {
        let (lock_perp, order_id) = (lock_id >> 16, lock_id & 0xffff);
        if lock_perp != perp_id {
            if strict_other_markets && other_market.is_none() {
                other_market = Some(error(format!(
                    "Perpl account {account_id} rests order {order_id} on perpetual {lock_perp}, \
                     not this strategy's {perp_id}; one wallet trades one strategy"
                )));
            }
            continue;
        }
        let order = read_order(lock_perp, order_id)?;
        let words: Vec<_> = order.chunks_exact(32).collect();
        if words.len() == ORDER_WORDS && read_u64(words[0])? == 0 {
            continue;
        }
        if words.len() != ORDER_WORDS
            || read_u64(words[0])? != account_id
            || read_u64(words[7])? != order_id
        {
            return Err(error(format!(
                "Perpl order lock {lock_id} is not account {account_id}'s order {order_id} \
                 on perpetual {perp_id}; the lock ID encoding may have changed"
            )));
        }
        own.push(RestingPerplOrder { order_id, lot });
    }
    Ok(RestingOrders::with_other_market(own, other_market))
}

/// `OrderLock[]` as `(orderLockId, lotLNS)` pairs.
fn decode_order_locks(data: &[u8]) -> Result<Vec<(u64, u128)>> {
    let word = |index: usize| {
        let start = index.checked_mul(32).ok_or_else(|| error("ABI overflow"))?;
        data.get(start..start + 32)
            .ok_or_else(|| error("Perpl getOrderLocks response is short"))
    };
    let offset = usize::try_from(read_u64(word(0)?)?)
        .map_err(|_| error("Perpl getOrderLocks offset exceeds usize"))?
        / 32;
    let count = usize::try_from(read_u64(word(offset)?)?)
        .map_err(|_| error("Perpl getOrderLocks length exceeds usize"))?;
    (0..count)
        .map(|index| {
            let base = offset + 1 + index * ORDER_LOCK_WORDS;
            Ok((read_u64(word(base)?)?, read_u128(word(base + 4)?)?))
        })
        .collect()
}

/// Logs from any account that can concern this one's orders. None of Perpl's
/// events index a field, so the filter is by event alone and the venue picks
/// out its own account's.
fn log_topics() -> LogTopics {
    LogTopics(vec![others_topics()])
}

/// For a venue whose orders are forwarded: every order event, since its own
/// requests arrive only through the filter (see [`all_topics`]).
fn forwarded_log_topics() -> LogTopics {
    LogTopics(vec![all_topics()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_rpc::mock_rpc;
    use serde_json::json;

    fn word(value: u128) -> String {
        format!("{value:064x}")
    }

    /// `getPerpetualInfo` for MON as mainnet returns it: the tuple offset,
    /// then the name and symbol offsets, then the fields, then the strings.
    fn perpetual_info(symbol: &str, price_decimals: u128, lot_decimals: u128) -> String {
        let mut head = vec![word(30 * 32), word(32 * 32)];
        head.extend([price_decimals, lot_decimals].map(word));
        head.resize(30, word(0));
        head[22] = word(4);
        let name = "MON Perp";
        let string = |text: &str| {
            format!(
                "{}{:0<64}",
                word(text.len() as u128),
                hex::encode(text.as_bytes())
            )
        };
        format!(
            "0x{}{}{}{}",
            word(32),
            head.concat(),
            string(name),
            string(symbol)
        )
    }

    fn exchange_info(collateral_decimals: u128) -> String {
        format!(
            "0x{}",
            [0, 0, 0, collateral_decimals, 0, 0].map(word).concat()
        )
    }

    #[test]
    fn fetches_a_perpetuals_units_from_the_exchange() {
        let (url, server) = mock_rpc(vec![
            ("eth_chainId", json!({"result": "0x8f"})),
            ("eth_call", json!({"result": perpetual_info("MON", 6, 0)})),
            ("eth_call", json!({"result": exchange_info(6)})),
        ]);
        let params = PerplMarketParams::fetch(
            &url,
            crate::evm::chains::MONAD_CHAIN_ID,
            super::super::DEFAULT_EXCHANGE,
            10,
            InstrumentId::from("PERPL.MONAUSDP"),
        )
        .unwrap();
        assert_eq!(
            params,
            PerplMarketParams {
                instrument: InstrumentId::from("PERPL.MONAUSDP"),
                perp_id: 10,
                price_decimals: 6,
                lot_decimals: 0,
                collateral_decimals: 6,
            }
        );
        server.join().unwrap();
    }

    #[test]
    fn fetch_refuses_wrong_chain_id_before_contract_calls() {
        let (url, server) = mock_rpc(vec![("eth_chainId", json!({"result": "0x8f"}))]);
        let error = PerplMarketParams::fetch(
            &url,
            crate::evm::chains::MONAD_TESTNET_CHAIN_ID,
            super::super::DEFAULT_EXCHANGE,
            10,
            InstrumentId::from("PERPL.MONAUSDP"),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("not chain 10143 (got 143)"),
            "{error}"
        );
        server.join().unwrap();
    }

    /// The exchange reverts with `AccountDoesNotExist` rather than return an
    /// empty account.
    #[test]
    fn an_address_with_no_account_reads_as_none() {
        let owner = "0x000000000000000000000000000000000000dead";
        let revert = format!(
            "0x{}{}",
            hex::encode(function_selector(ACCOUNT_DOES_NOT_EXIST)),
            &word(0xdead)
        );
        let (url, server) = mock_rpc(vec![
            (
                "eth_call",
                json!({"error": {"code": 3, "message": "execution reverted", "data": revert}}),
            ),
            (
                "eth_call",
                json!({"error": {"code": 3, "message": "execution reverted", "data": "0x12345678"}}),
            ),
        ]);
        let rpc = JsonRpc::new(url, None).unwrap();
        let exchange = super::super::DEFAULT_EXCHANGE;
        assert!(ChainAccount::read(&rpc, exchange, owner).unwrap().is_none());
        // Any other revert is an error, not a missing account.
        assert!(ChainAccount::read(&rpc, exchange, owner).is_err());
        server.join().unwrap();
    }

    /// A market ID mapped to the wrong instrument would trade one book while
    /// the strategy reads another.
    #[test]
    fn refuses_a_perpetual_that_is_not_the_instrument() {
        let (url, server) = mock_rpc(vec![
            ("eth_chainId", json!({"result": "0x8f"})),
            ("eth_call", json!({"result": perpetual_info("BTC", 1, 5)})),
        ]);
        let error = PerplMarketParams::fetch(
            &url,
            crate::evm::chains::MONAD_CHAIN_ID,
            super::super::DEFAULT_EXCHANGE,
            1,
            InstrumentId::from("PERPL.MONAUSDP"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("is BTC"), "{error}");
        server.join().unwrap();
    }

    /// A relisting trades under its asset's name: the listing version is not
    /// part of an instrument ID.
    #[test]
    fn an_instrument_names_its_asset_whatever_the_listing_version() {
        assert!(names_perpetual("SOLAUSDP", "SOL_v2"));
        assert!(names_perpetual("MONAUSDP", "MON"));
        assert!(!names_perpetual("SOLAUSDPV2", "SOL_v2"));
        assert!(!names_perpetual("MONAUSDP", "BTC"));
    }

    /// `getOrderLocks`: the array's offset, its length, then each lock.
    fn order_locks(locks: &[(u64, u128)]) -> Vec<u8> {
        let mut words = vec![uint_word(32), uint_word(locks.len() as u128)];
        for &(lock_id, lot) in locks {
            words.extend([u128::from(lock_id), 0, 0, 1, lot, 0].map(uint_word));
        }
        words.concat()
    }

    /// `getOrder` for `account_id`'s `order_id`, one word per field.
    fn order(account_id: u64, order_id: u64) -> Vec<u8> {
        let mut words = vec![uint_word(0); ORDER_WORDS];
        words[0] = uint_word(u128::from(account_id));
        words[7] = uint_word(u128::from(order_id));
        words.concat()
    }

    /// Lock IDs are `perp_id << 16 | order_id`, as mainnet showed for every
    /// resting account on the books checked.
    #[test]
    fn finds_the_orders_behind_the_account_order_locks() {
        let locks = decode_order_locks(&order_locks(&[(65_538, 20), (65_548, 30)])).unwrap();
        assert_eq!(locks, [(65_538, 20), (65_548, 30)]);
        let mut read = Vec::new();
        let orders = orders_from_locks(&locks, 1, 8100, true, |perp_id, order_id| {
            read.push((perp_id, order_id));
            Ok(order(8100, order_id))
        })
        .unwrap();
        assert!(orders.other_market.is_none());
        assert_eq!(read, [(1, 2), (1, 12)]);
        assert_eq!(
            orders
                .own
                .iter()
                .map(|order| order.order_id)
                .collect::<Vec<_>>(),
            [2, 12]
        );
        assert!(decode_order_locks(&order_locks(&[])).unwrap().is_empty());
    }

    #[test]
    fn an_order_on_another_perpetual_is_reported_in_strict_mode_and_ignored_in_sweep_mode() {
        let locks = [((10 << 16) | 4, 1), (65_538, 20)];
        let mut read = Vec::new();
        let strict = orders_from_locks(&locks, 1, 8100, true, |perp_id, order_id| {
            assert_eq!(perp_id, 1, "an order elsewhere is not read");
            read.push((perp_id, order_id));
            Ok(order(8100, order_id))
        })
        .unwrap();
        assert_eq!(read, [(1, 2)]);
        assert_eq!(strict.own.len(), 1);
        assert_eq!(strict.own[0].order_id, 2);
        let error = strict
            .other_market
            .expect("strict mode reports other perpetual");
        assert!(error.message().contains("on perpetual 10"), "{error:?}");

        let sweep = orders_from_locks(&locks, 1, 8100, false, |perp_id, order_id| {
            assert_eq!(perp_id, 1, "an order elsewhere is not read");
            Ok(order(8100, order_id))
        })
        .unwrap();
        assert_eq!(sweep.own.len(), 1);
        assert_eq!(sweep.own[0].order_id, 2);
        assert!(sweep.other_market.is_none());
    }

    /// A forwarded request lands in the forwarder's transaction, which comes
    /// back only through the log filter: the filter must let through the
    /// request and everything that says what it did.
    #[test]
    fn a_forwarded_venue_filters_for_every_order_event() {
        use crate::evm::abi::event_topic_hex;
        let LogTopics(filter) = forwarded_log_topics();
        for signature in [
            "OrderRequest(uint256,uint256,uint256,uint256,uint8,uint256,uint256,uint256,bool,bool,bool,uint256,uint256,uint256,uint256,uint256,uint256)",
            "OrderRequestV2(uint256,uint256,uint256,uint256,uint8,uint256,uint256,uint256,bool,bool,bool,uint256,uint256,uint256,uint256,uint256,uint256,bytes)",
            "OrderPlaced(uint256,uint256,uint256,int256,uint256)",
            "OrderChanged(uint256,uint256,uint256,uint256,uint256,uint256)",
            "OrderCancelled(uint256,int256,uint256)",
            "OrderBatchCompleted(uint256)",
            "OrderPostFailed(uint256)",
        ] {
            assert!(
                filter[0].contains(&event_topic_hex(signature)),
                "{signature}"
            );
        }
        // A direct venue gets its own transactions whole, so it filters for
        // others' fills and removals only.
        let LogTopics(direct) = log_topics();
        assert!(!direct[0].contains(&event_topic_hex("OrderBatchCompleted(uint256)")));
    }

    /// An order that filled or was cancelled between the lock read and its
    /// own reads back empty; the next round reads the locks again.
    #[test]
    fn a_lock_whose_order_reads_back_empty_is_skipped() {
        let orders = orders_from_locks(&[(65_538, 1), (65_539, 2)], 1, 8100, true, |_, order_id| {
            Ok(if order_id == 2 {
                vec![0; ORDER_WORDS * 32]
            } else {
                order(8100, order_id)
            })
        })
        .unwrap();
        assert_eq!(
            orders
                .own
                .iter()
                .map(|order| order.order_id)
                .collect::<Vec<_>>(),
            [3]
        );
    }

    /// A lock that does not decode to this account's order means the
    /// undocumented encoding changed: refuse rather than cancel blind.
    #[test]
    fn a_lock_that_reads_back_as_someone_else_order_stops_startup() {
        let error = orders_from_locks(&[(65_538, 1)], 1, 8100, true, |_, order_id| {
            Ok(order(8200, order_id))
        })
        .unwrap_err();
        assert!(
            error.message().contains("encoding may have changed"),
            "{error:?}"
        );
    }
}
