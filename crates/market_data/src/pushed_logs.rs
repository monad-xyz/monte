//! Proposed-block logs pushed by a node's `stateUpdates` and `receivedBlocks`
//! subscriptions, instead of fetched with
//! `eth_getBlockReceipts` after execution.
//!
//! `blockExecuted` items carry the watched contracts' logs without transaction
//! hashes; the raw transactions in `receivedBlocks` supply them. Any block the
//! subscriptions cannot answer for falls back to receipts.
use crate::rollup_blocks::{Frame, Payload, ReceivedItem};
use crate::evm_rpc::{EvmRpcClient, RpcLog, parse_hex_u64, to_hex_quantity};
use crate::onchain::proposed_logs::{ProposedBlock, select};
use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use sha3::{Digest, Keccak256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

/// The OP Stack `L1Block` predeploy. Every block writes it, so watching it
/// makes every block report, including blocks without the venue's logs.
pub(crate) const L1_BLOCK: &str = "0x4200000000000000000000000000000000000015";
const EXECUTED_DEADLINE: Duration = Duration::from_millis(300);
/// A subscription silent this long is taken as not served.
const SILENCE: Duration = Duration::from_secs(5);
const BLOCKS_KEPT: usize = 300;
const RECONNECT_DELAY: Duration = Duration::from_secs(1);
const MAX_ADDRESSES: usize = 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutedLog {
    transaction_index: String,
    log_index: String,
    address: String,
    topics: Vec<String>,
    data: String,
}

struct Received {
    number: u64,
    timestamp: String,
    transaction_hashes: Vec<String>,
}

enum Lookup {
    Ready(Vec<RpcLog>),
    /// Take this block from receipts, with the reason if it is worth logging.
    Receipts(Option<String>),
    Wait,
}

#[derive(Default)]
struct Cache {
    received: BTreeMap<String, Received>,
    received_order: Vec<String>,
    executed: BTreeMap<String, (u64, Vec<ExecutedLog>)>,
    executed_order: Vec<String>,
    /// Set once `stateUpdates` reports after (re)subscribing.
    first_executed: Option<u64>,
    last_received_item: Option<Instant>,
    last_state_item: Option<Instant>,
}

impl Cache {
    fn remember_received(&mut self, hash: String, block: Received) {
        if self.received.insert(hash.clone(), block).is_none() {
            self.received_order.push(hash);
        }
        trim(&mut self.received, &mut self.received_order);
    }

    fn remember_executed(&mut self, number: u64, hash: String, logs: Vec<ExecutedLog>) {
        self.first_executed.get_or_insert(number);
        if self.executed.insert(hash.clone(), (number, logs)).is_none() {
            self.executed_order.push(hash);
        }
        trim(&mut self.executed, &mut self.executed_order);
    }

    fn lookup(&self, now: Instant, block: &ProposedBlock, filters: &[JsonValue]) -> Lookup {
        if !self.live(now) || self.answers_from().is_none_or(|first| block.number < first) {
            return Lookup::Receipts(None);
        }
        let hash = block.hash.to_ascii_lowercase();
        let (Some(received), Some((_, logs))) =
            (self.received.get(&hash), self.executed.get(&hash))
        else {
            // Blocks execute in order: once a later one reports, this one
            // is not coming.
            let passed = self
                .executed
                .values()
                .any(|(number, _)| *number > block.number);
            return match passed {
                true => Lookup::Receipts(None),
                false => Lookup::Wait,
            };
        };
        match join(&hash, received, logs) {
            Ok(logs) => Lookup::Ready(select(logs, filters)),
            Err(error) => Lookup::Receipts(Some(format!("{error:#}"))),
        }
    }

    /// The oldest block the subscriptions can still answer for.
    fn answers_from(&self) -> Option<u64> {
        self.first_executed?;
        self.executed.values().map(|(number, _)| *number).min()
    }

    fn live(&self, now: Instant) -> bool {
        [self.last_received_item, self.last_state_item]
            .iter()
            .all(|seen| seen.is_some_and(|seen| now.duration_since(seen) < SILENCE))
    }
}

fn trim<T>(map: &mut BTreeMap<String, T>, order: &mut Vec<String>) {
    if order.len() > BLOCKS_KEPT {
        for hash in order.drain(..order.len() - BLOCKS_KEPT) {
            map.remove(&hash);
        }
    }
}

struct Shared {
    cache: Mutex<Cache>,
    changed: Notify,
}

/// Dropping it closes both subscriptions.
pub(crate) struct PushedLogs {
    rpc: EvmRpcClient,
    label: &'static str,
    shared: Arc<Shared>,
    received_task: JoinHandle<()>,
    /// Addresses watched besides [`L1_BLOCK`], and the subscription task.
    watching: Mutex<Option<(BTreeSet<String>, JoinHandle<()>)>>,
}

impl Drop for PushedLogs {
    fn drop(&mut self) {
        self.received_task.abort();
        if let Some((_, task)) = self.watching.lock().expect("watch lock").take() {
            task.abort();
        }
    }
}

impl PushedLogs {
    pub(crate) fn start(rpc: EvmRpcClient, label: &'static str) -> Self {
        let shared = Arc::new(Shared {
            cache: Mutex::new(Cache::default()),
            changed: Notify::new(),
        });
        let received_task = tokio::spawn(follow(
            rpc.clone(),
            label,
            json!(["receivedBlocks"]),
            shared.clone(),
            parse_received,
        ));
        Self {
            rpc,
            label,
            shared,
            received_task,
            watching: Mutex::new(None),
        }
    }

    /// `None` when the block's logs should come from receipts.
    pub(crate) async fn logs(
        &self,
        filters: &[JsonValue],
        block: &ProposedBlock,
    ) -> Option<Vec<RpcLog>> {
        let addresses = filter_addresses(filters)?;
        if !self.watches(&addresses) {
            self.watch(addresses);
            return None;
        }
        let deadline = Instant::now() + EXECUTED_DEADLINE;
        loop {
            let changed = self.shared.changed.notified();
            let lookup = self.shared.cache.lock().expect("cache lock").lookup(
                Instant::now(),
                block,
                filters,
            );
            match lookup {
                Lookup::Ready(logs) => return Some(logs),
                Lookup::Receipts(None) => return None,
                Lookup::Receipts(Some(problem)) => {
                    eprintln!(
                        "{}: pushed block {} ({}): {problem}; using receipts",
                        self.label, block.number, block.hash
                    );
                    return None;
                }
                Lookup::Wait => {}
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return None;
            }
        }
    }

    fn watches(&self, addresses: &BTreeSet<String>) -> bool {
        self.watching
            .lock()
            .expect("watch lock")
            .as_ref()
            .is_some_and(|(watched, _)| watched == addresses)
    }

    fn watch(&self, addresses: BTreeSet<String>) {
        let mut watching = self.watching.lock().expect("watch lock");
        if let Some((_, task)) = watching.take() {
            task.abort();
        }
        {
            let mut cache = self.shared.cache.lock().expect("cache lock");
            cache.first_executed = None;
            cache.executed.clear();
            cache.executed_order.clear();
            cache.last_state_item = None;
        }
        let mut watched: Vec<String> = addresses.iter().cloned().collect();
        watched.push(L1_BLOCK.to_owned());
        eprintln!(
            "{}: subscribing to stateUpdates for {} addresses",
            self.label,
            watched.len()
        );
        let task = tokio::spawn(follow(
            self.rpc.clone(),
            self.label,
            json!(["stateUpdates", {"addresses": watched}]),
            self.shared.clone(),
            parse_state_update,
        ));
        *watching = Some((addresses, task));
    }
}

/// `None` when a filter selects by topic alone or names too many addresses.
fn filter_addresses(filters: &[JsonValue]) -> Option<BTreeSet<String>> {
    let mut addresses = BTreeSet::new();
    for filter in filters {
        match &filter["address"] {
            JsonValue::String(one) => {
                addresses.insert(one.to_ascii_lowercase());
            }
            JsonValue::Array(many) if !many.is_empty() => {
                for one in many {
                    addresses.insert(one.as_str()?.to_ascii_lowercase());
                }
            }
            _ => return None,
        }
    }
    (!addresses.is_empty() && addresses.len() < MAX_ADDRESSES).then_some(addresses)
}

fn join(hash: &str, received: &Received, logs: &[ExecutedLog]) -> Result<Vec<RpcLog>> {
    logs.iter()
        .map(|log| {
            let index = usize::try_from(parse_hex_u64(&log.transaction_index)?)?;
            let transaction_hash = received
                .transaction_hashes
                .get(index)
                .with_context(|| format!("no transaction {index} in the received block"))?;
            Ok(RpcLog {
                address: Some(log.address.clone()),
                topics: log.topics.clone(),
                data: log.data.clone(),
                block_number: to_hex_quantity(received.number),
                transaction_index: log.transaction_index.clone(),
                log_index: log.log_index.clone(),
                transaction_hash: transaction_hash.clone(),
                block_hash: Some(hash.to_owned()),
                block_timestamp: Some(received.timestamp.clone()),
                removed: None,
                received_timestamp_ns: None,
            })
        })
        .collect()
}

/// One parsed subscription item, ready to apply under the cache lock.
enum Item {
    Received(String, Received),
    Executed(u64, String, Vec<ExecutedLog>),
    Forget(String),
    Notice,
}

impl Cache {
    /// Apply an item from `receivedBlocks` (`received`) or `stateUpdates`.
    fn apply(&mut self, received: bool, item: Item) {
        let seen = match received {
            true => &mut self.last_received_item,
            false => &mut self.last_state_item,
        };
        *seen = Some(Instant::now());
        match item {
            Item::Received(hash, block) => self.remember_received(hash, block),
            Item::Executed(number, hash, logs) => self.remember_executed(number, hash, logs),
            Item::Forget(hash) => {
                self.executed.remove(&hash);
                self.executed_order.retain(|kept| *kept != hash);
            }
            Item::Notice => {}
        }
    }
}

type Parse = fn(&str, &str) -> Result<Option<Item>>;

async fn follow(
    rpc: EvmRpcClient,
    label: &'static str,
    params: JsonValue,
    shared: Arc<Shared>,
    parse: Parse,
) {
    let kind = params[0].as_str().unwrap_or("?").to_owned();
    let received = kind == "receivedBlocks";
    loop {
        match rpc.subscribe(params.clone()).await {
            Ok((mut socket, subscription)) => {
                eprintln!("{label}: subscribed to {kind}");
                while let Some(message) = socket.next().await {
                    let text = match message {
                        Ok(Message::Text(text)) => text,
                        Ok(Message::Close(_)) | Err(_) => break,
                        Ok(_) => continue,
                    };
                    let item = match parse(&text, &subscription) {
                        Ok(Some(item)) => item,
                        Ok(None) => continue,
                        Err(error) => {
                            eprintln!("{label}: {kind} item skipped: {error:#}");
                            continue;
                        }
                    };
                    shared.cache.lock().expect("cache lock").apply(received, item);
                    shared.changed.notify_waiters();
                }
                eprintln!("{label}: {kind} subscription lost; reconnecting");
            }
            Err(error) if format!("{error:#}").contains("eth_subscribe failed") => {
                eprintln!("{label}: {kind} unavailable ({error:#}); using receipts");
                return;
            }
            Err(error) => {
                eprintln!("{label}: {kind} connect failed: {error:#}");
            }
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

fn parse_received(text: &str, subscription: &str) -> Result<Option<Item>> {
    let Some(item) = Frame::<ReceivedItem>::parse(text, subscription)? else {
        return Ok(None);
    };
    if item.kind.is_some() {
        return Ok(Some(Item::Notice));
    }
    let block = item
        .execution_payload
        .as_ref()
        .and_then(Payload::block)
        .context("receivedBlocks item without a payload")?;
    let missing = |name: &str| anyhow!("receivedBlocks payload without {name}");
    let transaction_hashes = block
        .transactions
        .as_ref()
        .ok_or_else(|| missing("transactions"))?
        .iter()
        .map(|raw| {
            let bytes =
                hex::decode(raw.trim_start_matches("0x")).context("transaction is not hex")?;
            Ok(format!("0x{}", hex::encode(Keccak256::digest(bytes))))
        })
        .collect::<Result<_>>()?;
    Ok(Some(Item::Received(
        block.block_hash.ok_or_else(|| missing("blockHash"))?.to_ascii_lowercase(),
        Received {
            number: parse_hex_u64(block.block_number.ok_or_else(|| missing("blockNumber"))?)?,
            timestamp: block.timestamp.ok_or_else(|| missing("timestamp"))?.to_owned(),
            transaction_hashes,
        },
    )))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateItem<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a str>,
    #[serde(borrow)]
    block: Option<BlockRef<'a>>,
    #[serde(default)]
    logs: Vec<ExecutedLog>,
    state_root_matches: Option<bool>,
}

#[derive(Deserialize)]
struct BlockRef<'a> {
    number: Option<&'a str>,
    hash: Option<&'a str>,
}

fn parse_state_update(text: &str, subscription: &str) -> Result<Option<Item>> {
    let Some(item) = Frame::<StateItem>::parse(text, subscription)? else {
        return Ok(None);
    };
    let hash = || {
        item.block
            .as_ref()
            .and_then(|block| block.hash)
            .map(str::to_ascii_lowercase)
            .with_context(|| format!("{:?} item without block.hash", item.kind))
    };
    Ok(Some(match item.kind {
        Some("blockExecuted") => {
            let number = item
                .block
                .as_ref()
                .and_then(|block| block.number)
                .context("blockExecuted without block.number")?;
            Item::Executed(parse_hex_u64(number)?, hash()?, item.logs)
        }
        Some("blockAborted") => Item::Forget(hash()?),
        Some("blockStateRoot") if item.state_root_matches == Some(false) => Item::Forget(hash()?),
        Some(_) => Item::Notice,
        None => bail!("stateUpdates item without a type"),
    }))
}

#[cfg(test)]
#[path = "pushed_logs_tests.rs"]
mod tests;
