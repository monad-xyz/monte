//! Minimal Alloy-style MIP-16 (`eth_queryLogs`, `eth_queryBlocks`) client and
//! [`LogSource`] for bounded historical backfills.
//!
//! Request ranges are server-limited: `toBlock` stays fixed at the backfill's
//! `END_BLOCK`, and each page advances `fromBlock` to `cursorBlock + 1`.

use super::BlockRef;
use super::source::{
    LogBatch, LogSource, MAX_CONCURRENT_LOG_REQUESTS, STATE_LAG_DELAYS, log_position,
    retry_state_lag,
};
use crate::evm_rpc::{EvmRpcClient, RpcLog, hex_seconds_to_ns, parse_hex_u64, to_hex_quantity};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use std::{cell::RefCell, collections::BTreeMap};

/// Maximum headers held in memory so boundary lookups inside a page stay cached.
const BLOCK_CACHE_LIMIT: usize = 50_000;

/// Minimal MIP-16 `logs` fields needed to decode and archive events.
const LOG_FIELDS: &[&str] = &[
    "address",
    "blockNumber",
    "transactionHash",
    "transactionIndex",
    "logIndex",
    "topics",
    "data",
];

/// Minimal MIP-16 `blocks` fields needed to build [`BlockRef`].
const BLOCK_FIELDS: &[&str] = &["number", "hash", "timestamp"];

// ---------------------------------------------------------------------------
// Alloy-style MIP-16 RPC types & request functions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryBlockRef {
    pub number: String,
    #[allow(dead_code)]
    pub hash: String,
    #[allow(dead_code)]
    pub parent_hash: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryPage<T> {
    #[allow(dead_code)]
    pub from_block: QueryBlockRef,
    #[allow(dead_code)]
    pub to_block: QueryBlockRef,
    pub cursor_block: QueryBlockRef,
    pub data: T,
}

impl<T> QueryPage<T> {
    fn cursor_number(&self, expected_from: u64, expected_to: u64) -> Result<u64> {
        let cursor = parse_hex_u64(&self.cursor_block.number)?;
        ensure!(
            (expected_from..=expected_to).contains(&cursor),
            "MIP-16 cursorBlock {cursor} outside requested {expected_from}..={expected_to}"
        );
        Ok(cursor)
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct QueryLogsFields {
    pub logs: &'static [&'static str],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryLogsParams {
    pub from_block: String,
    pub to_block: String,
    pub order: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<JsonValue>,
    pub fields: QueryLogsFields,
}

impl QueryLogsParams {
    pub(crate) fn new(from_block: u64, to_block: u64) -> Self {
        Self {
            from_block: to_hex_quantity(from_block),
            to_block: to_hex_quantity(to_block),
            order: "asc",
            filter: None,
            fields: QueryLogsFields { logs: LOG_FIELDS },
        }
    }

    pub(crate) fn with_filter(mut self, filter: &JsonValue) -> Self {
        self.filter = Some(lowercase_hex(filter));
        self
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct QueryBlocksFields {
    pub blocks: &'static [&'static str],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryBlocksParams {
    pub from_block: String,
    pub to_block: String,
    pub order: &'static str,
    pub fields: QueryBlocksFields,
}

impl QueryBlocksParams {
    pub(crate) fn new(from_block: u64, to_block: u64) -> Self {
        Self {
            from_block: to_hex_quantity(from_block),
            to_block: to_hex_quantity(to_block),
            order: "asc",
            fields: QueryBlocksFields {
                blocks: BLOCK_FIELDS,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct QueryLogsData {
    pub logs: Vec<RpcLog>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct QueryBlocksData {
    pub blocks: Vec<QueryBlock>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct QueryBlock {
    pub number: String,
    pub hash: String,
    pub timestamp: String,
}

impl QueryBlock {
    fn into_block_ref(self) -> Result<BlockRef> {
        Ok(BlockRef {
            number: parse_hex_u64(&self.number)?,
            hash: self.hash,
            timestamp_ns: hex_seconds_to_ns(&self.timestamp)?,
        })
    }
}

/// Request a single MIP-16 `eth_queryLogs` page.
pub(crate) async fn query_logs(
    rpc: &EvmRpcClient,
    params: &QueryLogsParams,
) -> Result<QueryPage<QueryLogsData>> {
    let payload = json!([params]);
    retry_state_lag(
        || rpc.rpc("eth_queryLogs", payload.clone()),
        &STATE_LAG_DELAYS,
    )
    .await
    .with_context(|| {
        format!(
            "eth_queryLogs failed for {}..={}",
            params.from_block, params.to_block
        )
    })
}

/// Request a single MIP-16 `eth_queryBlocks` page.
pub(crate) async fn query_blocks(
    rpc: &EvmRpcClient,
    params: &QueryBlocksParams,
) -> Result<QueryPage<QueryBlocksData>> {
    let payload = json!([params]);
    retry_state_lag(
        || rpc.rpc("eth_queryBlocks", payload.clone()),
        &STATE_LAG_DELAYS,
    )
    .await
    .with_context(|| {
        format!(
            "eth_queryBlocks failed for {}..={}",
            params.from_block, params.to_block
        )
    })
}

/// Lowercase all string values inside a JSON filter (MIP-16 uses lowercase hex).
fn lowercase_hex(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::String(s) => JsonValue::String(s.to_ascii_lowercase()),
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(lowercase_hex).collect()),
        JsonValue::Object(map) => JsonValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), lowercase_hex(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// LogSource implementation backed by MIP-16
// ---------------------------------------------------------------------------

/// Logs and block headers read via MIP-16 (`eth_queryLogs` / `eth_queryBlocks`).
pub(crate) struct Mip16LogSource {
    rpc: EvmRpcClient,
    blocks: RefCell<BTreeMap<u64, BlockRef>>,
}

impl Mip16LogSource {
    pub(crate) fn new(rpc: EvmRpcClient) -> Self {
        Self {
            rpc,
            blocks: RefCell::new(BTreeMap::new()),
        }
    }

    fn cache_blocks(&self, fetched: impl IntoIterator<Item = BlockRef>) {
        let mut blocks = self.blocks.borrow_mut();
        for block in fetched {
            blocks.insert(block.number, block);
        }
        while blocks.len() > BLOCK_CACHE_LIMIT {
            blocks.pop_first();
        }
    }
}

impl LogSource for Mip16LogSource {
    /// Send the full remaining `from..=max_to` range to the server and advance
    /// by the server's `cursorBlock` (ignoring client-side `batch` limits).
    async fn next_log_batch(
        &self,
        filters: &[JsonValue],
        from: u64,
        max_to: u64,
        _batch: u64,
    ) -> Result<LogBatch> {
        let (through, mut logs) = match filters {
            [] => (max_to, Vec::new()),
            [filter] => {
                let params = QueryLogsParams::new(from, max_to).with_filter(filter);
                let page = query_logs(&self.rpc, &params).await?;
                let through = page.cursor_number(from, max_to)?;
                (through, page.data.logs)
            }
            many => (max_to, self.logs(many, from, max_to).await?),
        };
        logs.sort_by_key(log_position);
        self.prefetch_blocks(from, through).await?;
        Ok(LogBatch { through, logs })
    }

    async fn logs(&self, filters: &[JsonValue], from: u64, to: u64) -> Result<Vec<RpcLog>> {
        if filters.is_empty() || from > to {
            return Ok(Vec::new());
        }
        let requests = filters.iter().map(|filter| async move {
            let mut out = Vec::new();
            let mut cur = from;
            loop {
                let params = QueryLogsParams::new(cur, to).with_filter(filter);
                let page = query_logs(&self.rpc, &params).await?;
                let cursor = page.cursor_number(cur, to)?;
                out.extend(page.data.logs);
                if cursor == to {
                    return Ok::<_, anyhow::Error>(out);
                }
                cur = cursor + 1;
            }
        });
        let mut logs: Vec<RpcLog> = futures_util::stream::iter(requests)
            .buffer_unordered(MAX_CONCURRENT_LOG_REQUESTS)
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .flatten()
            .collect();
        logs.sort_by_key(log_position);
        Ok(logs)
    }

    async fn block(&self, number: u64) -> Result<BlockRef> {
        if let Some(block) = self.blocks.borrow().get(&number) {
            return Ok(block.clone());
        }
        let page = query_blocks(&self.rpc, &QueryBlocksParams::new(number, number)).await?;
        let block = page
            .data
            .blocks
            .into_iter()
            .next()
            .with_context(|| format!("eth_queryBlocks returned no header for block {number}"))?
            .into_block_ref()?;
        self.cache_blocks(std::iter::once(block.clone()));
        Ok(block)
    }

    async fn prefetch_blocks(&self, from: u64, to: u64) -> Result<()> {
        if to < from || (to - from) as usize >= BLOCK_CACHE_LIMIT {
            return Ok(());
        }
        let (missing_from, missing_to) = {
            let blocks = self.blocks.borrow();
            let Some(first) = (from..=to).find(|n| !blocks.contains_key(n)) else {
                return Ok(());
            };
            let last = (first..=to)
                .rev()
                .find(|n| !blocks.contains_key(n))
                .unwrap_or(first);
            (first, last)
        };
        let mut cur = missing_from;
        while cur <= missing_to {
            let page = query_blocks(&self.rpc, &QueryBlocksParams::new(cur, missing_to)).await?;
            let cursor = page.cursor_number(cur, missing_to)?;
            let fetched: Vec<BlockRef> = page
                .data
                .blocks
                .into_iter()
                .map(QueryBlock::into_block_ref)
                .collect::<Result<_>>()?;
            self.cache_blocks(fetched);
            if cursor == missing_to {
                break;
            }
            cur = cursor + 1;
        }
        Ok(())
    }

    fn remember_block(&self, block: BlockRef) {
        self.cache_blocks(std::iter::once(block));
    }

    fn cached_block(&self, number: u64) -> Option<BlockRef> {
        self.blocks.borrow().get(&number).cloned()
    }
}
