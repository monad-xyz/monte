use crate::recorder_common::{WsStr, parse_decimal_f64};
use crate::replay::hyperliquid::HyperliquidLevel;
use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use flate2::read::DeflateDecoder;
use serde::Deserialize;
use std::io::Read;

/// Sentinel for levels whose order count is unavailable (such as `l2` diffs).
/// Replay and live publishing map negative `num_orders` to `order_count: None`.
const UNKNOWN_ORDER_COUNT: i64 = -1;

/// Book maintained strictly from the `l2` channel (initial snapshot + diffs),
/// untouched by `bbo` updates so index-based removals in `WsL2Diff.r` always
/// refer to the previous `l2` message.
pub(super) struct L2StreamBook {
    bids: Vec<(f64, f64)>,
    asks: Vec<(f64, f64)>,
}

impl L2StreamBook {
    pub(super) fn from_snapshot(bids: &[HyperliquidLevel], asks: &[HyperliquidLevel]) -> Self {
        Self {
            bids: bids.iter().map(|l| (l.price, l.size)).collect(),
            asks: asks.iter().map(|l| (l.price, l.size)).collect(),
        }
    }

    pub(super) fn apply_diff(
        &mut self,
        venue: &str,
        removed: &[Vec<usize>; 2],
        updates: &[Vec<WsL2LevelUpdate<'_>>; 2],
    ) -> Result<()> {
        apply_l2_side_diff(venue, &mut self.bids, &removed[0], &updates[0], true)?;
        apply_l2_side_diff(venue, &mut self.asks, &removed[1], &updates[1], false)
    }

    pub(super) fn to_levels(&self) -> (Vec<HyperliquidLevel>, Vec<HyperliquidLevel>) {
        let map = |side: &[(f64, f64)]| {
            side.iter()
                .map(|&(price, size)| HyperliquidLevel {
                    price,
                    size,
                    num_orders: UNKNOWN_ORDER_COUNT,
                })
                .collect()
        };
        (map(&self.bids), map(&self.asks))
    }
}

fn apply_l2_side_diff(
    venue: &str,
    side: &mut Vec<(f64, f64)>,
    removed: &[usize],
    updates: &[WsL2LevelUpdate<'_>],
    descending: bool,
) -> Result<()> {
    if !removed.is_empty() {
        let len = side.len();
        let mut drop_mask = vec![false; len];
        for &idx in removed {
            ensure!(
                idx < len,
                "Hyperliquid l2 diff removal index {idx} out of bounds for {len} levels"
            );
            drop_mask[idx] = true;
        }
        let mut keep = 0;
        for (idx, drop_flag) in drop_mask.into_iter().enumerate() {
            if !drop_flag {
                side[keep] = side[idx];
                keep += 1;
            }
        }
        side.truncate(keep);
    }
    for update in updates {
        let price = parse_decimal_f64(venue, &update.price, "level px")?;
        let size = parse_decimal_f64(venue, &update.size, "level sz")?;
        if let Some(existing) = side.iter_mut().find(|(p, _)| *p == price) {
            existing.1 = size;
        } else {
            side.push((price, size));
        }
    }
    if descending {
        side.sort_by(|a, b| b.0.total_cmp(&a.0));
    } else {
        side.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    Ok(())
}

/// Upper bound on a decompressed `WsL2Diff` JSON payload (20 levels/side is a
/// few KiB; capping avoids unbounded memory growth on a corrupt frame).
pub(super) const MAX_DECOMPRESSED_BYTES: usize = 1024 * 1024;

/// Decompresses a base64-encoded raw DEFLATE (`RFC 1951`) `WsL2Diff` payload.
pub(super) fn decompress_diff(encoded: &str) -> Result<Vec<u8>> {
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .context("failed to base64-decode Hyperliquid l2 diff")?;
    let mut decompressed = Vec::new();
    DeflateDecoder::new(&compressed[..])
        .take((MAX_DECOMPRESSED_BYTES + 1) as u64)
        .read_to_end(&mut decompressed)
        .context("failed to deflate-decompress Hyperliquid l2 diff")?;
    ensure!(
        decompressed.len() <= MAX_DECOMPRESSED_BYTES,
        "Hyperliquid l2 diff exceeds maximum decompressed size of {MAX_DECOMPRESSED_BYTES} bytes"
    );
    Ok(decompressed)
}

#[derive(Deserialize)]
pub(super) enum WsL2<'a> {
    #[serde(rename = "s", borrow)]
    Snapshot(super::WsL2Book<'a>),
    #[serde(rename = "u", borrow)]
    Uncompressed(WsL2Diff<'a>),
    #[serde(rename = "c", borrow)]
    Compressed(WsStr<'a>),
}

#[derive(Deserialize)]
pub(super) struct WsL2Diff<'a> {
    #[serde(rename = "c", borrow)]
    pub(super) coin: WsStr<'a>,
    #[serde(rename = "t")]
    pub(super) time: i64,
    #[serde(rename = "l", borrow)]
    pub(super) levels: [Vec<WsL2LevelUpdate<'a>>; 2],
    #[serde(rename = "r")]
    pub(super) removed: [Vec<usize>; 2],
}

#[derive(Deserialize)]
pub(super) struct WsL2LevelUpdate<'a> {
    #[serde(rename = "p", borrow)]
    price: WsStr<'a>,
    #[serde(rename = "s", borrow)]
    size: WsStr<'a>,
}
