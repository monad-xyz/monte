//! Live on-chain `PendleLimitRouter.OrderFilledV2` fills for `PENDLELOB`.
//!
//! Pendle's Socket.IO stream sends full books without trade prints, while
//! fills settle on chain through the deterministic `PendleLimitRouter`
//! contract (`0x000000000000c9b3e2c3ec88b1b4c0cd853f4321`). Each fill keeps the
//! log's own fields, plus the `pyIndex` needed to price it, which the log
//! leaves out.
//!
//! `PendleYieldToken._pyIndexCurrent()` emits `NewInterestIndex` on the first
//! fill of each block, so watching `NewInterestIndex` on fill blocks keeps
//! `pyIndex` exact with zero per-fill `eth_call`s.

mod blocks;

use crate::evm_rpc::{EvmRpcClient, RpcLog, parse_hex_u64, parse_new_head_message};
use crate::onchain::resolve::RpcViews;
use crate::pendle::events::yt_new_interest_index_topic;
use crate::recorder_common::now_timestamp_ns;
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::StreamExt;
use monte_venues::evm::abi::{abi_words, address_word, event_topic_hex};
use monte_venues::evm::hex::{address_hex, decode_hex_data, parse_contract_address};
use monte_venues::evm::market_definition::view;
use monte_venues::pendle_lob::VENUE;
use num_bigint::BigUint;
use num_traits::Zero;
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant, interval};

static ORDER_FILLED_V2_TOPIC: LazyLock<String> = LazyLock::new(|| {
    event_topic_hex(
        "OrderFilledV2(bytes32,uint8,address,address,uint256,uint256,uint256,uint256,address,address)",
    )
});

/// Number of recently published fill identities retained across shallow reorgs.
const DEDUP_CAPACITY: usize = 4_096;
/// Maximum canonical block history retained for shallow reorg detection.
const REORG_LOOKBACK: usize = 16;
/// RPC request timeout for `PendleLimitRouter` fill polling.
const RPC_TIMEOUT_SECS: u64 = 15;

pub(crate) fn order_filled_v2_topic() -> &'static str {
    &ORDER_FILLED_V2_TOPIC
}

/// The fields of one `PendleLimitRouter.OrderFilledV2` log. Amounts are in raw
/// token units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OrderFilledV2 {
    pub(crate) block_number: u64,
    pub(crate) transaction_index: u64,
    pub(crate) log_index: u64,
    pub(crate) transaction_hash: String,
    pub(crate) order_hash: String,
    /// The maker's `IPLimitOrderType.OrderType`: 0 `SY_FOR_PT`, 1 `PT_FOR_SY`,
    /// 2 `SY_FOR_YT`, 3 `YT_FOR_SY`.
    pub(crate) order_type: u8,
    pub(crate) yt_address: String,
    pub(crate) token: String,
    pub(crate) net_input_from_maker: BigUint,
    pub(crate) net_output_to_maker: BigUint,
    pub(crate) fee_amount: BigUint,
    pub(crate) notional_volume: BigUint,
    pub(crate) maker: String,
    pub(crate) taker: String,
}

/// Fill routed from a per-chain watcher into `App::run_loop`.
#[derive(Clone, Debug)]
pub(super) struct DispatchedFill {
    pub(super) target_index: usize,
    pub(super) received_ns: i64,
    pub(super) block_ns: i64,
    pub(super) py_index: BigUint,
    pub(super) fill: OrderFilledV2,
}

/// One recorded market watched on a chain. Markets can share a YT.
#[derive(Clone, Debug)]
pub(super) struct WatchedTarget {
    pub(super) target_index: usize,
    pub(super) yt_address: String,
}

/// Per-chain RPC settings for watching `PendleLimitRouter.OrderFilledV2`.
#[derive(Clone, Debug)]
pub(super) struct ChainFillConfig {
    pub(super) chain_id: u64,
    pub(super) limit_router: String,
    pub(super) http_url: String,
    pub(super) ws_url: Option<String>,
    pub(super) poll_interval: Duration,
    pub(super) max_block_range: u64,
    pub(super) silence_limit: Duration,
    pub(super) ws_subscribe_timeout: Duration,
    pub(super) targets: Vec<WatchedTarget>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcBlockHeader {
    timestamp: String,
    number: String,
    hash: String,
    parent_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockHeader {
    timestamp_ns: i64,
    number: u64,
    hash: String,
    parent_hash: String,
}

/// Decode one `PendleLimitRouter.OrderFilledV2` RPC log.
pub(crate) fn decode_order_filled_v2(log: &RpcLog) -> Result<OrderFilledV2> {
    ensure!(
        log.topics.len() == 4,
        "{VENUE} OrderFilledV2 expected 4 topics, got {}",
        log.topics.len()
    );
    ensure!(
        log.topics[0].eq_ignore_ascii_case(order_filled_v2_topic()),
        "{VENUE} unexpected OrderFilledV2 topic0 {}",
        log.topics[0]
    );
    let order_hash = topic_word(log, 1, "orderHash")?;
    let order_type = topic_word(log, 2, "orderType")?;
    ensure!(
        order_type[..31].iter().all(|&b| b == 0),
        "{VENUE} OrderFilledV2 orderType topic out of range: {}",
        log.topics[2]
    );
    let yt_address = word_address(&topic_word(log, 3, "YT")?, "YT")?;

    let words = abi_words(&log.data).map_err(|err| anyhow!("{VENUE} OrderFilledV2 data: {err}"))?;
    ensure!(
        words.len() >= 7,
        "{VENUE} OrderFilledV2 data expected at least 7 words, got {}",
        words.len()
    );

    Ok(OrderFilledV2 {
        block_number: parse_hex_u64(&log.block_number)?,
        transaction_index: parse_hex_u64(&log.transaction_index)?,
        log_index: parse_hex_u64(&log.log_index)?,
        transaction_hash: log.transaction_hash.to_ascii_lowercase(),
        order_hash: format!("0x{}", hex::encode(order_hash)),
        order_type: order_type[31],
        yt_address,
        token: word_address(&words[0], "token")?,
        net_input_from_maker: BigUint::from_bytes_be(&words[1]),
        net_output_to_maker: BigUint::from_bytes_be(&words[2]),
        fee_amount: BigUint::from_bytes_be(&words[3]),
        notional_volume: BigUint::from_bytes_be(&words[4]),
        maker: word_address(&words[5], "maker")?,
        taker: word_address(&words[6], "taker")?,
    })
}

fn topic_word(log: &RpcLog, index: usize, field: &str) -> Result<[u8; 32]> {
    let topic = &log.topics[index];
    decode_hex_data(topic)
        .with_context(|| format!("{VENUE} invalid OrderFilledV2 {field} topic"))?
        .try_into()
        .map_err(|_| anyhow!("{VENUE} OrderFilledV2 {field} topic is not 32 bytes: {topic}"))
}

fn word_address(word: &[u8], field: &str) -> Result<String> {
    ensure!(
        word[..12].iter().all(|&b| b == 0),
        "{VENUE} OrderFilledV2 {field} is not an address: 0x{}",
        hex::encode(word)
    );
    let mut address = [0u8; 20];
    address.copy_from_slice(&word[12..]);
    Ok(address_hex(&address))
}

/// Decode one `YT.NewInterestIndex(uint256 indexed newIndex)` log.
pub(crate) fn decode_new_interest_index(log: &RpcLog) -> Result<(String, BigUint)> {
    ensure!(
        log.topics.len() == 2,
        "{VENUE} NewInterestIndex expected 2 topics, got {}",
        log.topics.len()
    );
    ensure!(
        log.topics[0].eq_ignore_ascii_case(yt_new_interest_index_topic()),
        "{VENUE} unexpected NewInterestIndex topic0 {}",
        log.topics[0]
    );
    let raw_addr = log
        .address
        .as_deref()
        .context("NewInterestIndex log missing address")?;
    let yt_address = address_hex(
        &parse_contract_address(raw_addr)
            .map_err(|err| anyhow!("{VENUE} NewInterestIndex address {raw_addr:?}: {err}"))?,
    );
    let idx_bytes = decode_hex_data(&log.topics[1])
        .with_context(|| format!("{VENUE} invalid NewInterestIndex topic1"))?;
    ensure!(
        idx_bytes.len() == 32,
        "{VENUE} NewInterestIndex topic1 expected 32 bytes, got {}",
        idx_bytes.len()
    );
    let py_index = BigUint::from_bytes_be(&idx_bytes);
    ensure!(
        !py_index.is_zero(),
        "{VENUE} NewInterestIndex emitted zero pyIndex for {yt_address}"
    );
    Ok((yt_address, py_index))
}

// A reorg can move a transaction behind unrelated logs. Match the event
// content within the transaction, including its occurrence number when a
// transaction emits identical fills. Keep the block log index in the row.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FillEvent {
    tx_hash: String,
    topics: Vec<String>,
    data: String,
}

type FillIdentity = (Arc<FillEvent>, usize);

struct Deduplicator {
    order: VecDeque<FillIdentity>,
    seen: HashSet<FillIdentity>,
}

impl Deduplicator {
    fn new() -> Self {
        Self {
            order: VecDeque::with_capacity(DEDUP_CAPACITY),
            seen: HashSet::with_capacity(DEDUP_CAPACITY),
        }
    }

    fn insert(&mut self, key: FillIdentity) -> bool {
        if !self.seen.insert(key.clone()) {
            return false;
        }
        if self.order.len() == DEDUP_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(key);
        true
    }
}

enum BlockLog {
    NewIndex { yt: String, py_index: BigUint },
    Fill(OrderFilledV2, FillIdentity),
}

enum FillPollError {
    Transient(anyhow::Error),
    Fatal(anyhow::Error),
}

impl From<anyhow::Error> for FillPollError {
    fn from(err: anyhow::Error) -> Self {
        Self::Fatal(err)
    }
}

impl From<monte_venues::evm::EvmError> for FillPollError {
    fn from(err: monte_venues::evm::EvmError) -> Self {
        Self::Fatal(anyhow!(err))
    }
}

/// Spawn one background fill watcher per configured chain. Any fatal error is
/// delivered on the returned channel so the recorder exits fail-closed.
pub(super) fn spawn_fill_watchers(
    chains: Vec<ChainFillConfig>,
) -> Option<mpsc::Receiver<Result<Vec<DispatchedFill>>>> {
    if chains.is_empty() {
        return None;
    }
    let (tx, rx) = mpsc::channel(256);
    for chain in chains {
        let tx = tx.clone();
        tokio::spawn(async move {
            if let Err(err) = watch_chain_fills(chain, &tx).await {
                let _ = tx.send(Err(err)).await;
            }
        });
    }
    Some(rx)
}

async fn fetch_block_header(
    rpc: &EvmRpcClient,
    chain_id: u64,
    tag: &str,
) -> Result<Option<BlockHeader>> {
    let raw: Option<RpcBlockHeader> = rpc
        .rpc("eth_getBlockByNumber", json!([tag, false]))
        .await
        .with_context(|| format!("{VENUE} chain {chain_id} eth_getBlockByNumber({tag}) failed"))?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    Ok(Some(BlockHeader {
        timestamp_ns: parse_hex_u64(&raw.timestamp)?
            .checked_mul(1_000_000_000)
            .and_then(|ns| i64::try_from(ns).ok())
            .context("invalid block timestamp")?,
        number: parse_hex_u64(&raw.number)?,
        hash: raw.hash.to_ascii_lowercase(),
        parent_hash: raw.parent_hash.to_ascii_lowercase(),
    }))
}

fn record_canonical_block(
    canonical_blocks: &mut VecDeque<(u64, String)>,
    number: u64,
    hash: String,
) {
    while canonical_blocks.back().is_some_and(|(n, _)| *n >= number) {
        canonical_blocks.pop_back();
    }
    canonical_blocks.push_back((number, hash));
    while canonical_blocks.len() > REORG_LOOKBACK {
        canonical_blocks.pop_front();
    }
}

fn truncate_canonical_blocks(
    canonical_blocks: &mut VecDeque<(u64, String)>,
    ancestor: Option<u64>,
) {
    match ancestor {
        Some(anc) => {
            while canonical_blocks.back().is_some_and(|(n, _)| *n > anc) {
                canonical_blocks.pop_back();
            }
        }
        None => canonical_blocks.clear(),
    }
}

/// Compare the HTTP endpoint's latest block against our tracked canonical block
/// history to detect normal progression, same-height replacement blocks, and
/// shallow reorgs.
///
/// Returns `Ok(None)` when `http_head` is already committed with the same hash,
/// or `Ok(Some((scan_from, keep_ancestor)))` with the inclusive block height to
/// start scanning from and the highest verified ancestor to retain.
async fn resolve_scan_start(
    rpc: &EvmRpcClient,
    chain_id: u64,
    canonical_blocks: &VecDeque<(u64, String)>,
    http_head: &BlockHeader,
) -> std::result::Result<Option<(u64, Option<u64>)>, FillPollError> {
    let Some((last_block, last_hash)) = canonical_blocks.back() else {
        return Ok(Some((http_head.number, None)));
    };
    if http_head.number == *last_block && http_head.hash == *last_hash {
        return Ok(None);
    }
    if http_head.number == *last_block + 1 && http_head.parent_hash == *last_hash {
        return Ok(Some((*last_block + 1, Some(*last_block))));
    }

    for &(num, ref hash) in canonical_blocks.iter().rev() {
        if num > http_head.number {
            continue;
        }
        let matches = if num == http_head.number {
            hash == &http_head.hash
        } else if num + 1 == http_head.number {
            hash == &http_head.parent_hash
        } else {
            let tag = format!("0x{num:x}");
            let Some(hdr) = fetch_block_header(rpc, chain_id, &tag)
                .await
                .map_err(FillPollError::Transient)?
            else {
                return Err(FillPollError::Transient(anyhow!(
                    "{VENUE} chain {chain_id} eth_getBlockByNumber({tag}) returned null during reorg check"
                )));
            };
            hdr.hash == *hash
        };
        if matches {
            if num == http_head.number {
                return Ok(None);
            }
            return Ok(Some((num + 1, Some(num))));
        }
    }

    let floor = canonical_blocks
        .front()
        .map(|(n, _)| *n)
        .unwrap_or(http_head.number)
        .min(http_head.number);
    Ok(Some((floor, None)))
}

async fn watch_chain_fills(
    cfg: ChainFillConfig,
    tx: &mpsc::Sender<Result<Vec<DispatchedFill>>>,
) -> Result<()> {
    let rpc = EvmRpcClient::new(cfg.http_url.clone(), cfg.ws_url.clone(), RPC_TIMEOUT_SECS)?;
    let chain_hex: String = rpc
        .rpc("eth_chainId", json!([]))
        .await
        .with_context(|| format!("{VENUE} chain {} eth_chainId failed", cfg.chain_id))?;
    let rpc_chain_id = parse_hex_u64(&chain_hex)?;
    ensure!(
        rpc_chain_id == cfg.chain_id,
        "{VENUE} fill RPC returned chainId {rpc_chain_id}, expected {}",
        cfg.chain_id
    );

    let code: String = rpc
        .rpc("eth_getCode", json!([&cfg.limit_router, "latest"]))
        .await
        .with_context(|| {
            format!(
                "{VENUE} chain {} eth_getCode({}) failed",
                cfg.chain_id, cfg.limit_router
            )
        })?;
    let trimmed_code = code.trim();
    ensure!(
        trimmed_code.len() > 2 && trimmed_code != "0x0",
        "{VENUE} chain {} PendleLimitRouter {} has no deployed code",
        cfg.chain_id,
        cfg.limit_router
    );

    let mut targets_by_yt: HashMap<String, Vec<WatchedTarget>> = HashMap::new();
    for target in &cfg.targets {
        targets_by_yt
            .entry(target.yt_address.clone())
            .or_default()
            .push(target.clone());
    }
    let mut yt_addresses: Vec<String> = targets_by_yt.keys().cloned().collect();
    yt_addresses.sort();
    let yt_topic_words: Vec<String> = yt_addresses
        .iter()
        .map(|addr| {
            let parsed = parse_contract_address(addr)
                .map_err(|err| anyhow!("{VENUE} YT address {addr:?}: {err}"))?;
            Ok(format!("0x{}", hex::encode(address_word(&parsed))))
        })
        .collect::<Result<Vec<_>>>()?;

    let start_header = fetch_block_header(&rpc, cfg.chain_id, "latest")
        .await?
        .ok_or_else(|| {
            anyhow!(
                "{VENUE} chain {} initial eth_getBlockByNumber(latest) returned null",
                cfg.chain_id
            )
        })?;
    let mut canonical_blocks = VecDeque::with_capacity(REORG_LOOKBACK);
    canonical_blocks.push_back((start_header.number, start_header.hash));

    let mut py_indices = seed_py_indices(&rpc, cfg.chain_id, &yt_addresses).await?;
    let mut dedup = Deduplicator::new();
    let mut last_rpc_ok = Instant::now();
    let mut pending_head: Option<u64> = None;

    let mut ws_sub = if rpc.has_websocket() {
        match tokio::time::timeout(cfg.ws_subscribe_timeout, rpc.subscribe(json!(["newHeads"])))
            .await
        {
            Ok(Ok(sub)) => Some(sub),
            Ok(Err(err)) => {
                eprintln!(
                    "{VENUE} chain {} eth_subscribe(newHeads) failed ({err:#}); continuing with HTTP polling",
                    cfg.chain_id
                );
                None
            }
            Err(_) => {
                eprintln!(
                    "{VENUE} chain {} eth_subscribe(newHeads) timed out after {:?}; continuing with HTTP polling",
                    cfg.chain_id, cfg.ws_subscribe_timeout
                );
                None
            }
        }
    } else {
        None
    };

    let mut poll = interval(cfg.poll_interval);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let should_poll = if let Some((ws, sub_id)) = ws_sub.as_mut() {
            tokio::select! {
                // A quiet socket is normal. Give HTTP a chance to report
                // progress before deciding whether outstanding work stalled.
                _ = poll.tick() => true,
                frame = ws.next() => {
                    let parsed = match frame {
                        Some(Ok(msg)) => parse_new_head_message(msg, sub_id),
                        Some(Err(err)) => Err(err).context(format!(
                            "{VENUE} chain {} newHeads websocket read failed",
                            cfg.chain_id
                        )),
                        None => Err(anyhow!(
                            "{VENUE} chain {} newHeads websocket closed",
                            cfg.chain_id
                        )),
                    };
                    match parsed {
                        Ok(Some(ws_head)) => {
                            pending_head = Some(pending_head.map_or(ws_head, |cur| cur.max(ws_head)));
                            true
                        }
                        Ok(None) => false,
                        Err(err) => {
                            eprintln!(
                                "{err:#}; dropping newHeads websocket and continuing with HTTP polling"
                            );
                            ws_sub = None;
                            true
                        }
                    }
                }
            }
        } else {
            poll.tick().await;
            true
        };

        if !should_poll {
            continue;
        }

        let http_head = match fetch_block_header(&rpc, cfg.chain_id, "latest").await {
            Ok(Some(hdr)) => hdr,
            Ok(None) => {
                let err = anyhow!(
                    "{VENUE} chain {} eth_getBlockByNumber(latest) returned null",
                    cfg.chain_id
                );
                if last_rpc_ok.elapsed() > cfg.silence_limit {
                    return Err(err);
                }
                eprintln!("{err:#}; retrying on next poll tick");
                continue;
            }
            Err(err) => {
                if last_rpc_ok.elapsed() > cfg.silence_limit {
                    return Err(err);
                }
                eprintln!("{err:#}; retrying on next poll tick");
                continue;
            }
        };

        // Remember work announced by either transport. A stale HTTP
        // replica returning the committed height cannot erase a failed scan.
        pending_head = Some(pending_head.map_or(http_head.number, |n| n.max(http_head.number)));

        let scan_plan =
            match resolve_scan_start(&rpc, cfg.chain_id, &canonical_blocks, &http_head).await {
                Ok(plan) => plan,
                Err(FillPollError::Fatal(err)) => return Err(err),
                Err(FillPollError::Transient(err)) => {
                    if last_rpc_ok.elapsed() > cfg.silence_limit {
                        return Err(err);
                    }
                    eprintln!("{err:#}; retrying on next poll tick");
                    continue;
                }
            };

        let Some((scan_from, mut rewind_ancestor)) = scan_plan else {
            if pending_head.is_some_and(|w| w > http_head.number) {
                if last_rpc_ok.elapsed() > cfg.silence_limit {
                    bail!(
                        "{VENUE} chain {} HTTP head {} lagged observed head {:?} past silence limit {:?}",
                        cfg.chain_id,
                        http_head.number,
                        pending_head,
                        cfg.silence_limit
                    );
                }
            } else {
                pending_head = None;
                last_rpc_ok = Instant::now();
            }
            continue;
        };

        let mut from = scan_from;
        let mut applied_rewind = false;
        while from <= http_head.number {
            let to = (from + cfg.max_block_range - 1).min(http_head.number);
            let expected_parent = canonical_blocks
                .iter()
                .rev()
                .find(|(height, _)| height.checked_add(1) == Some(from))
                .map(|(_, hash)| hash.as_str());
            let expected_to_hash = (to == http_head.number).then_some(http_head.hash.as_str());
            match fetch_range_fills(
                &rpc,
                cfg.chain_id,
                &cfg.limit_router,
                &yt_topic_words,
                &targets_by_yt,
                &mut py_indices,
                &mut dedup,
                from,
                to,
                expected_parent,
                expected_to_hash,
            )
            .await
            {
                Ok((fills, to_header)) => {
                    if !applied_rewind {
                        truncate_canonical_blocks(&mut canonical_blocks, rewind_ancestor.take());
                        applied_rewind = true;
                    }
                    record_canonical_block(&mut canonical_blocks, to_header.number, to_header.hash);
                    // A moving WS head can stay ahead even as every scan
                    // succeeds. Only a lack of cursor progress is silence.
                    last_rpc_ok = Instant::now();
                    if pending_head.is_some_and(|w| to_header.number >= w) {
                        pending_head = None;
                    }
                    if !fills.is_empty() && tx.send(Ok(fills)).await.is_err() {
                        return Ok(());
                    }
                    from = to + 1;
                }
                Err(FillPollError::Fatal(err)) => return Err(err),
                Err(FillPollError::Transient(err)) => {
                    if last_rpc_ok.elapsed() > cfg.silence_limit {
                        return Err(err);
                    }
                    eprintln!("{err:#}; retrying on next poll tick");
                    break;
                }
            }
        }
    }
}

async fn fetch_py_index(
    rpc: &EvmRpcClient,
    chain_id: u64,
    yt: &str,
    block_tag: JsonValue,
) -> Result<BigUint> {
    let views = RpcViews::new(rpc.clone(), block_tag.clone());
    let raw = view(&views, yt, "pyIndexCurrent()", &[])
        .await
        .map_err(|err| {
            anyhow!("{VENUE} chain {chain_id} YT {yt} pyIndexCurrent({block_tag}): {err}")
        })?;
    ensure!(
        raw.len() >= 32,
        "{VENUE} chain {chain_id} YT {yt} pyIndexCurrent({block_tag}) returned {} bytes",
        raw.len()
    );
    let py_index = BigUint::from_bytes_be(&raw[..32]);
    ensure!(
        !py_index.is_zero(),
        "{VENUE} chain {chain_id} YT {yt} pyIndexCurrent({block_tag}) returned 0"
    );
    Ok(py_index)
}

async fn seed_py_indices(
    rpc: &EvmRpcClient,
    chain_id: u64,
    yt_addresses: &[String],
) -> Result<HashMap<String, BigUint>> {
    let mut out = HashMap::with_capacity(yt_addresses.len());
    for yt in yt_addresses {
        out.insert(
            yt.clone(),
            fetch_py_index(rpc, chain_id, yt, json!("latest")).await?,
        );
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_range_fills(
    rpc: &EvmRpcClient,
    chain_id: u64,
    limit_router: &str,
    yt_topic_words: &[String],
    targets_by_yt: &HashMap<String, Vec<WatchedTarget>>,
    py_indices: &mut HashMap<String, BigUint>,
    dedup: &mut Deduplicator,
    from_block: u64,
    to_block: u64,
    expected_parent: Option<&str>,
    expected_to_hash: Option<&str>,
) -> std::result::Result<(Vec<DispatchedFill>, BlockHeader), FillPollError> {
    let headers = blocks::headers(
        rpc,
        chain_id,
        from_block,
        to_block,
        expected_parent,
        expected_to_hash,
    )
    .await
    .map_err(FillPollError::Transient)?;
    let to_header = headers[&to_block].clone();
    let fill_logs = blocks::logs(
        rpc,
        chain_id,
        &headers,
        from_block..=to_block,
        json!({
            "address": limit_router,
            "topics": [order_filled_v2_topic(), JsonValue::Null, JsonValue::Null, yt_topic_words],
        }),
    )
    .await
    .map_err(FillPollError::Transient)?;

    let mut occurrences = HashMap::new();
    let mut positions = HashSet::new();
    let mut raw_fills = Vec::new();
    let mut min_block = u64::MAX;
    let mut max_block = 0u64;
    let mut fill_yts = HashSet::new();
    for log in fill_logs {
        let raw = decode_order_filled_v2(&log)?;
        if !targets_by_yt.contains_key(&raw.yt_address)
            || !positions.insert((raw.block_number, raw.log_index))
        {
            continue;
        }
        let event = Arc::new(FillEvent {
            tx_hash: raw.transaction_hash.clone(),
            topics: log.topics.iter().map(|s| s.to_ascii_lowercase()).collect(),
            data: log.data.to_ascii_lowercase(),
        });
        let count = occurrences.entry(event.clone()).or_insert(0);
        *count += 1;
        min_block = min_block.min(raw.block_number);
        max_block = max_block.max(raw.block_number);
        fill_yts.insert(raw.yt_address.clone());
        raw_fills.push((raw, (event, *count)));
    }
    if raw_fills.is_empty() {
        return Ok((Vec::new(), to_header));
    }

    // Include intervening blocks: the index can change between fills.
    let mut yt_list: Vec<String> = fill_yts.into_iter().collect();
    yt_list.sort();
    let index_logs = blocks::logs(
        rpc,
        chain_id,
        &headers,
        min_block..=max_block,
        json!({"address": yt_list, "topics": [yt_new_interest_index_topic()]}),
    )
    .await
    .map_err(FillPollError::Transient)?;

    let mut merged: Vec<((u64, u64, u64), BlockLog)> =
        Vec::with_capacity(raw_fills.len() + index_logs.len());
    for log in &index_logs {
        let block_number = parse_hex_u64(&log.block_number)?;
        let tx_index = parse_hex_u64(&log.transaction_index)?;
        let log_index = parse_hex_u64(&log.log_index)?;
        let (yt, py_index) = decode_new_interest_index(log)?;
        merged.push((
            (block_number, tx_index, log_index),
            BlockLog::NewIndex { yt, py_index },
        ));
    }
    for (raw, identity) in raw_fills {
        let key = (raw.block_number, raw.transaction_index, raw.log_index);
        merged.push((key, BlockLog::Fill(raw, identity)));
    }
    merged.sort_by_key(|(pos, _)| *pos);

    // If a YT's first fill in this block range was not preceded by a
    // NewInterestIndex event inside the range (for example, an AMM swap on an
    // earlier block already advanced _pyIndexStored), refresh pyIndexCurrent()
    // before using it so we never reuse a stale startup index.
    let mut first_fill_pos: HashMap<&str, (u64, u64, u64)> = HashMap::new();
    let mut first_index_pos: HashMap<&str, (u64, u64, u64)> = HashMap::new();
    for (pos, event) in &merged {
        match event {
            BlockLog::Fill(raw, _) => {
                first_fill_pos
                    .entry(raw.yt_address.as_str())
                    .or_insert(*pos);
            }
            BlockLog::NewIndex { yt, .. } => {
                first_index_pos.entry(yt.as_str()).or_insert(*pos);
            }
        }
    }
    for yt in &yt_list {
        let Some(&fill_pos) = first_fill_pos.get(yt.as_str()) else {
            continue;
        };
        let index_pos = first_index_pos.get(yt.as_str()).copied();
        let needs_refresh = index_pos.is_none_or(|idx_pos| fill_pos < idx_pos);
        if needs_refresh {
            // Use the same fork as the logs. If an index update follows
            // this fill, read state before the first block in the range.
            let first = &headers[&min_block];
            let hash = if index_pos.is_some() && min_block > 0 {
                &first.parent_hash
            } else {
                &first.hash
            };
            let tag = json!({"blockHash": hash, "requireCanonical": true});
            let refreshed = fetch_py_index(rpc, chain_id, yt, tag)
                .await
                .map_err(FillPollError::Transient)?;
            py_indices.insert(yt.clone(), refreshed);
        }
    }

    // Timestamp after all fill and index RPCs finish; App::run_loop also
    // enforces a lower bound at the last rotation cutoff before archiving.
    let received_ns = now_timestamp_ns()?;
    let mut dispatched = Vec::new();
    for (_, event) in merged {
        match event {
            BlockLog::NewIndex { yt, py_index } => {
                py_indices.insert(yt, py_index);
            }
            BlockLog::Fill(raw, identity) => {
                if !dedup.insert(identity) {
                    continue;
                }
                let py_index = py_indices.get(&raw.yt_address).ok_or_else(|| {
                    anyhow!(
                        "{VENUE} chain {chain_id} missing pyIndex for YT {}",
                        raw.yt_address
                    )
                })?;
                let Some(targets) = targets_by_yt.get(&raw.yt_address) else {
                    continue;
                };
                for target in targets {
                    dispatched.push(DispatchedFill {
                        target_index: target.target_index,
                        received_ns,
                        block_ns: headers[&raw.block_number].timestamp_ns,
                        py_index: py_index.clone(),
                        fill: raw.clone(),
                    });
                }
            }
        }
    }
    Ok((dispatched, to_header))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn word_u128_hex(v: u128) -> String {
        format!("{v:064x}")
    }

    fn word_addr_hex(addr: &str) -> String {
        let stripped = addr.strip_prefix("0x").unwrap_or(addr);
        format!("{:0>64}", stripped.to_ascii_lowercase())
    }

    fn make_fill_log(
        order_type: u8,
        yt: &str,
        token: &str,
        net_in: u128,
        net_out: u128,
        fee: u128,
        notional_vol: u128,
    ) -> RpcLog {
        let data = format!(
            "0x{}{}{}{}{}{}{}",
            word_addr_hex(token),
            word_u128_hex(net_in),
            word_u128_hex(net_out),
            word_u128_hex(fee),
            word_u128_hex(notional_vol),
            word_addr_hex("0x1111111111111111111111111111111111111111"),
            word_addr_hex("0x888888888889758f76e7103c6cbf23abbf58f946"),
        );
        RpcLog {
            address: Some(monte_venues::pendle_lob::LIMIT_ROUTER.to_owned()),
            topics: vec![
                order_filled_v2_topic().to_owned(),
                format!("0x{:064x}", 0xabcdu64),
                format!("0x{order_type:064x}"),
                format!("0x{}", word_addr_hex(yt)),
            ],
            data,
            block_number: "0x1971d2a".to_owned(),
            transaction_index: "0x1".to_owned(),
            log_index: "0x5".to_owned(),
            transaction_hash: "0x11e3d555061b4f7f9fd9b15079151d731253ed0c7042604a632165b2b515ebe2"
                .to_owned(),
            block_hash: None,
            block_timestamp: None,
            removed: Some(false),
            received_timestamp_ns: None,
        }
    }

    #[test]
    fn topic_matches_live_ethereum_order_filled_v2_signature() {
        assert_eq!(
            order_filled_v2_topic(),
            "0x338aa396bce529256f46f1d51f463cc5be80195004e47cf0a1527507d3840447"
        );
        assert_eq!(
            yt_new_interest_index_topic(),
            "0x71475f2f645813fdbebf53a58968008bff11ee21a58f01c5a9cc263d0bc4703d"
        );
    }

    #[test]
    fn keeps_every_field_of_a_real_fill() {
        // Real Ethereum tx 0x11e3d555..: SY_FOR_YT, settled in reUSD's SY.
        let fill = decode_order_filled_v2(&make_fill_log(
            2,
            "0x953ef92d2fbfdb204f3004ed6e45a7a45e63b58d",
            "0x5086bf358635b81d8c47c66d1c8b9e567db70c72",
            45_106_703_764_823_732_833,
            1_539_356_106_768_126_166_989,
            1_408_086_326_041_086_120,
            1_327_595_712_244_199_306_073,
        ))
        .unwrap();
        assert_eq!(
            fill,
            OrderFilledV2 {
                block_number: 0x1971d2a,
                transaction_index: 1,
                log_index: 5,
                transaction_hash:
                    "0x11e3d555061b4f7f9fd9b15079151d731253ed0c7042604a632165b2b515ebe2".to_owned(),
                order_hash: format!("0x{:064x}", 0xabcdu64),
                order_type: 2,
                yt_address: "0x953ef92d2fbfdb204f3004ed6e45a7a45e63b58d".to_owned(),
                token: "0x5086bf358635b81d8c47c66d1c8b9e567db70c72".to_owned(),
                net_input_from_maker: 45_106_703_764_823_732_833u128.into(),
                net_output_to_maker: 1_539_356_106_768_126_166_989u128.into(),
                fee_amount: 1_408_086_326_041_086_120u128.into(),
                notional_volume: 1_327_595_712_244_199_306_073u128.into(),
                maker: "0x1111111111111111111111111111111111111111".to_owned(),
                taker: "0x888888888889758f76e7103c6cbf23abbf58f946".to_owned(),
            }
        );
    }

    #[test]
    fn rejects_a_log_that_is_not_an_order_filled_v2() {
        let yt = "0x953ef92d2fbfdb204f3004ed6e45a7a45e63b58d";
        let good = || make_fill_log(0, yt, yt, 1, 1, 0, 1);
        assert!(decode_order_filled_v2(&good()).is_ok());
        let breaks: [fn(&mut RpcLog); 5] = [
            |log| log.topics[0] = format!("0x{:064x}", 1),
            |log| log.topics[2] = format!("0x{:064x}", 256),
            |log| log.topics[3] = format!("0x{}", "f".repeat(64)),
            |log| log.topics.truncate(3),
            |log| log.data.truncate(2 + 64 * 6),
        ];
        for (index, break_it) in breaks.into_iter().enumerate() {
            let mut log = good();
            break_it(&mut log);
            assert!(decode_order_filled_v2(&log).is_err(), "case {index}");
        }
    }
}
