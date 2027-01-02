//! Single-pass byte-slice JSON scanner for canonical Polymarket WebSocket
//! frames. Any escaped string, non-leading `event_type`, duplicate known key,
//! or malformed/unexpected token returns `None` so the caller falls back to
//! `serde_json` without changing semantics or diagnostics.

use super::{
    BookSnapshotMsg, Level, ParsedEvent, ParsedTrade, PriceChangeGrouper, ReportedBbo,
    parse_feed_sequence,
};
use crate::recorder_common::{
    parse_buy_sell_side, parse_non_negative_decimal_f64, parse_positive_decimal_f64,
};

/// Exact IEEE-754 `f64` powers of ten (`10^0..=10^22`). Because every `10^k`
/// for `k <= 22` is exact in IEEE-754 binary64 (`5^22 < 2^53`), dividing any
/// exact mantissa (`<= 15` significant digits, `< 2^53`) by `POW10_F64[k]`
/// performs a single correctly rounded IEEE-754 division with zero
/// double-rounding error, matching `str::parse::<f64>()` bit-for-bit.
const POW10_F64: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

#[inline(always)]
fn has_zero_byte(word: u64) -> bool {
    word.wrapping_sub(0x0101_0101_0101_0101) & !word & 0x8080_8080_8080_8080 != 0
}

/// Exact decimal `f64` fast path for standard unsigned decimal strings with
/// `<= 15` significant digits and `<= 22` fractional digits. Returns `None` for
/// signs, exponents, whitespace, non-digits, or wider precision so callers fall
/// back to `str::parse::<f64>()`.
#[inline]
fn parse_exact_unsigned_decimal(raw: &str) -> Option<(u64, u32)> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut mantissa: u64 = 0;
    let mut mantissa_digits: u32 = 0;
    let mut has_digit = false;
    let mut seen_dot = false;
    let mut frac_digits: u32 = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            has_digit = true;
            if seen_dot {
                if frac_digits >= 22 {
                    return None;
                }
                frac_digits += 1;
            }
            let d = (b - b'0') as u64;
            if mantissa != 0 || d != 0 {
                // Bound total mantissa width (including trailing zeros) to 15
                // decimal digits so `mantissa < 10^15 < 2^53 < u64::MAX`.
                mantissa_digits += 1;
                if mantissa_digits > 15 {
                    return None;
                }
                mantissa = mantissa * 10 + d;
            }
            i += 1;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
            i += 1;
            if i == bytes.len() {
                return None;
            }
        } else {
            return None;
        }
    }

    if !has_digit {
        return None;
    }
    Some((mantissa, frac_digits))
}

#[inline]
fn parse_positive_decimal_fast(raw: &str, field: &str) -> Option<f64> {
    if let Some((mantissa, frac_digits)) = parse_exact_unsigned_decimal(raw)
        && mantissa > 0
    {
        return Some((mantissa as f64) / POW10_F64[frac_digits as usize]);
    }
    parse_positive_decimal_f64("Polymarket", raw, field).ok()
}

#[inline]
fn parse_non_negative_decimal_fast(raw: &str, field: &str) -> Option<f64> {
    if let Some((mantissa, frac_digits)) = parse_exact_unsigned_decimal(raw) {
        return Some((mantissa as f64) / POW10_F64[frac_digits as usize]);
    }
    parse_non_negative_decimal_f64("Polymarket", raw, field).ok()
}

#[inline]
fn parse_reported_bbo_fast(raw: Option<&str>, field: &str) -> Option<ReportedBbo> {
    let Some(raw) = raw else {
        return Some(ReportedBbo::Absent);
    };
    if let Some((mantissa, frac_digits)) = parse_exact_unsigned_decimal(raw) {
        return Some(if mantissa == 0 {
            ReportedBbo::Empty
        } else {
            ReportedBbo::Price((mantissa as f64) / POW10_F64[frac_digits as usize])
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(ReportedBbo::Empty);
    }
    let price = parse_non_negative_decimal_f64("Polymarket", trimmed, field).ok()?;
    Some(if price == 0.0 {
        ReportedBbo::Empty
    } else {
        ReportedBbo::Price(price)
    })
}

#[inline]
fn parse_timestamp_ms_fast(raw: &str, field: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if !bytes.is_empty() && bytes.len() <= 13 {
        let mut ms: i64 = 0;
        let mut all_digits = true;
        for &b in bytes {
            if b.is_ascii_digit() {
                ms = ms * 10 + (b - b'0') as i64;
            } else {
                all_digits = false;
                break;
            }
        }
        if all_digits
            && ms > 0
            && let Some(ns) = ms.checked_mul(1_000_000)
        {
            return Some(ns);
        }
    }
    super::parse_timestamp_ms_str(raw, field).ok()
}

#[inline(always)]
fn claim(seen: &mut u32, bit: u32) -> bool {
    if (*seen & bit) != 0 {
        return false;
    }
    *seen |= bit;
    true
}

pub(in crate::polymarket) struct FastParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

impl<'a> FastParser<'a> {
    pub(in crate::polymarket) fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            at: 0,
        }
    }

    pub(in crate::polymarket) fn is_finished(&self) -> bool {
        self.at == self.bytes.len()
    }

    #[inline(always)]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    #[inline]
    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    #[inline(always)]
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.at += 1;
            return true;
        }
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// Scans an unescaped JSON string directly as a borrowed slice of `self.text`,
    /// advancing 8 bytes per iteration via SWAR until a quote, backslash, or
    /// control byte is reached.
    #[inline]
    fn parse_str(&mut self) -> Option<&'a str> {
        if self.peek() != Some(b'"') {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return None;
            }
        }
        self.at += 1;
        let start = self.at;
        let bytes = self.bytes;
        let mut i = start;
        while i + 8 <= bytes.len() {
            let chunk: [u8; 8] = bytes[i..i + 8].try_into().expect("8 bytes");
            let w = u64::from_le_bytes(chunk);
            let quote = w ^ 0x2222_2222_2222_2222;
            let slash = w ^ 0x5c5c_5c5c_5c5c_5c5c;
            let ctrl = w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080;
            if has_zero_byte(quote) || has_zero_byte(slash) || ctrl != 0 {
                break;
            }
            i += 8;
        }
        self.finish_str(start, i)
    }

    #[inline(always)]
    fn finish_str(&mut self, start: usize, mut i: usize) -> Option<&'a str> {
        let bytes = self.bytes;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' {
                self.at = i + 1;
                return self.text.get(start..i);
            }
            if b == b'\\' || b < 0x20 {
                return None;
            }
            i += 1;
        }
        None
    }

    #[inline]
    fn parse_opt_str(&mut self) -> Option<Option<&'a str>> {
        if !matches!(self.peek(), Some(b'"' | b'n')) {
            self.skip_ws();
        }
        match self.peek()? {
            b'"' => self.parse_str().map(Some),
            b'n' => self.eat_null().then_some(None),
            _ => None,
        }
    }

    #[inline]
    fn parse_opt_u64(&mut self) -> Option<Option<u64>> {
        if !matches!(self.peek(), Some(b'"' | b'n' | b'0'..=b'9')) {
            self.skip_ws();
        }
        match self.peek()? {
            b'"' => {
                let raw = self.parse_str()?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Some(None)
                } else {
                    Some(Some(trimmed.parse::<u64>().ok()?))
                }
            }
            b'n' => self.eat_null().then_some(None),
            b'0'..=b'9' => {
                let start = self.at;
                if self.bytes[self.at] == b'0' {
                    self.at += 1;
                    if matches!(self.peek(), Some(b'0'..=b'9')) {
                        return None;
                    }
                } else {
                    while let Some(b'0'..=b'9') = self.peek() {
                        self.at += 1;
                    }
                }
                if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
                    return None;
                }
                let num = self.text.get(start..self.at)?.parse::<u64>().ok()?;
                Some(Some(num))
            }
            _ => None,
        }
    }

    fn skip_value(&mut self, depth: u8) -> bool {
        if depth > 64 {
            return false;
        }
        self.skip_ws();
        let Some(b) = self.peek() else {
            return false;
        };
        match b {
            b'"' => self.parse_str().is_some(),
            b'{' => {
                self.at += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return true;
                }
                loop {
                    if self.parse_str().is_none() || !self.eat(b':') || !self.skip_value(depth + 1)
                    {
                        return false;
                    }
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b'}');
                }
            }
            b'[' => {
                self.at += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return true;
                }
                loop {
                    if !self.skip_value(depth + 1) {
                        return false;
                    }
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b']');
                }
            }
            b't' => self.eat_literal(b"true"),
            b'f' => self.eat_literal(b"false"),
            b'n' => self.eat_null(),
            b'-' | b'0'..=b'9' => {
                let start = self.at;
                if b == b'-' {
                    self.at += 1;
                }
                match self.peek() {
                    Some(b'0') => {
                        self.at += 1;
                        if matches!(self.peek(), Some(b'0'..=b'9')) {
                            return false;
                        }
                    }
                    Some(b'1'..=b'9') => {
                        self.at += 1;
                        while let Some(b'0'..=b'9') = self.peek() {
                            self.at += 1;
                        }
                    }
                    _ => return false,
                }
                if self.peek() == Some(b'.') {
                    self.at += 1;
                    let frac_start = self.at;
                    while let Some(b'0'..=b'9') = self.peek() {
                        self.at += 1;
                    }
                    if self.at == frac_start {
                        return false;
                    }
                }
                let mut has_exp = false;
                if matches!(self.peek(), Some(b'e' | b'E')) {
                    has_exp = true;
                    self.at += 1;
                    if matches!(self.peek(), Some(b'+' | b'-')) {
                        self.at += 1;
                    }
                    let exp_start = self.at;
                    while let Some(b'0'..=b'9') = self.peek() {
                        self.at += 1;
                    }
                    if self.at == exp_start {
                        return false;
                    }
                }
                if has_exp || self.at - start > 19 {
                    return self
                        .text
                        .get(start..self.at)
                        .is_some_and(|raw| raw.parse::<f64>().ok().is_some_and(f64::is_finite));
                }
                true
            }
            _ => false,
        }
    }

    #[inline(always)]
    fn eat_literal(&mut self, lit: &[u8]) -> bool {
        if let Some(tail) = self.bytes.get(self.at..)
            && tail.starts_with(lit)
        {
            self.at += lit.len();
            true
        } else {
            false
        }
    }

    #[inline(always)]
    fn eat_null(&mut self) -> bool {
        self.eat_literal(b"null")
    }

    /// Consumes `, "key":` inside a JSON object, or returns `Some(None)` on `}`.
    #[inline(always)]
    fn next_field(&mut self) -> Option<Option<&'a str>> {
        if self.eat(b'}') {
            return Some(None);
        }
        if !self.eat(b',') {
            return None;
        }
        self.skip_ws();
        let key = self.parse_str()?;
        self.eat(b':').then_some(Some(key))
    }

    pub(in crate::polymarket) fn parse_event(&mut self) -> Option<ParsedEvent> {
        if !self.eat(b'{') {
            return None;
        }
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Some(ParsedEvent::Ignored);
        }
        // Canonical Polymarket frames place `"event_type"` first so a single
        // pass dispatches immediately without scanning `bids`/`asks` twice.
        if self.parse_str()? != "event_type" || !self.eat(b':') {
            return None;
        }
        match self.parse_opt_str()? {
            Some("book") => self.parse_book_rest(),
            Some("price_change") => self.parse_price_change_rest(),
            Some("last_trade_price") => self.parse_last_trade_price_rest(),
            Some("tick_size_change") => self.parse_tick_size_change_rest(),
            _ => self.parse_ignored_rest(),
        }
    }

    fn parse_ignored_rest(&mut self) -> Option<ParsedEvent> {
        while self.eat(b',') {
            self.skip_ws();
            let key = self.parse_str()?;
            if !self.eat(b':') || key == "event_type" {
                return None;
            }
            if self.peek() == Some(b'"') {
                self.parse_str()?;
            } else if !self.skip_value(0) {
                return None;
            }
        }
        self.eat(b'}').then_some(ParsedEvent::Ignored)
    }

    #[inline]
    fn parse_book_level(&mut self, field: &str) -> Option<Option<Level>> {
        // Canonical fast path: `{"price":"...","size":"..."}`.
        let saved = self.at;
        if self.eat(b'{')
            && let Some(price_raw) = self.eat_prefixed_short_str(br#""price":""#)
            && self.eat(b',')
            && let Some(size_raw) = self.eat_prefixed_short_str(br#""size":""#)
            && self.eat(b'}')
        {
            let price = parse_positive_decimal_fast(price_raw, field)?;
            let size = parse_non_negative_decimal_fast(size_raw, field)?;
            return Some((size > 0.0).then_some(Level { price, size }));
        }
        self.at = saved;

        if !self.eat(b'{') {
            return None;
        }
        let mut price_raw: Option<&'a str> = None;
        let mut size_raw: Option<&'a str> = None;
        let mut seen: u32 = 0;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return None;
        }
        loop {
            let key = self.parse_str()?;
            if !self.eat(b':') {
                return None;
            }
            match key {
                "price" => {
                    if !claim(&mut seen, 1) {
                        return None;
                    }
                    price_raw = Some(self.parse_str()?);
                }
                "size" => {
                    if !claim(&mut seen, 2) {
                        return None;
                    }
                    size_raw = Some(self.parse_str()?);
                }
                _ => {
                    if !self.skip_value(0) {
                        return None;
                    }
                }
            }
            if self.eat(b',') {
                continue;
            }
            if !self.eat(b'}') {
                return None;
            }
            break;
        }
        let price = parse_positive_decimal_fast(price_raw?, field)?;
        let size = parse_non_negative_decimal_fast(size_raw?, field)?;
        Some((size > 0.0).then_some(Level { price, size }))
    }

    #[inline]
    fn scan_short_str(&mut self) -> Option<&'a str> {
        let start = self.at;
        self.finish_str(start, start)
    }

    #[inline(always)]
    fn eat_prefixed_short_str(&mut self, prefix: &[u8]) -> Option<&'a str> {
        let tail = self.bytes.get(self.at..)?;
        if tail.starts_with(prefix) {
            self.at += prefix.len();
            return self.scan_short_str();
        }
        None
    }

    fn parse_book_levels(&mut self, field: &str) -> Option<Vec<Level>> {
        if !self.eat(b'[') {
            return None;
        }
        if self.eat(b']') {
            return Some(Vec::new());
        }
        // Pre-count `{` before the closing `]` in 8-byte SWAR chunks so
        // `Vec<Level>` allocates its exact final capacity with zero reallocs.
        let start = self.at;
        let bytes = self.bytes;
        let mut count = 0usize;
        let mut i = start;
        while i + 8 <= bytes.len() {
            let chunk: [u8; 8] = bytes[i..i + 8].try_into().expect("8 bytes");
            let w = u64::from_le_bytes(chunk);
            let close = has_zero_byte(w ^ 0x5d5d_5d5d_5d5d_5d5d);
            let slash = has_zero_byte(w ^ 0x5c5c_5c5c_5c5c_5c5c);
            if close || slash {
                break;
            }
            let x = w ^ 0x7b7b_7b7b_7b7b_7b7b;
            let high = ((x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f) | x)
                & 0x8080_8080_8080_8080;
            count += (!(high | 0x7f7f_7f7f_7f7f_7f7f)).count_ones() as usize;
            i += 8;
        }
        while i < bytes.len() {
            let b = bytes[i];
            if b == b']' {
                break;
            }
            if b == b'\\' {
                count = ((bytes.len() - start) / 32).clamp(1, 64);
                break;
            }
            if b == b'{' {
                count += 1;
            }
            i += 1;
        }
        let max_levels = i.saturating_sub(start) / 24 + 1;
        let mut levels = Vec::with_capacity(count.min(max_levels).max(1));
        loop {
            if let Some(level) = self.parse_book_level(field)? {
                levels.push(level);
            }
            if self.eat(b',') {
                continue;
            }
            if !self.eat(b']') {
                return None;
            }
            return Some(levels);
        }
    }

    fn parse_book_rest(&mut self) -> Option<ParsedEvent> {
        let mut asset_id: Option<&'a str> = None;
        let mut timestamp: Option<&'a str> = None;
        let mut hash: Option<&'a str> = None;
        let mut epoch: Option<&'a str> = None;
        let mut seq: Option<u64> = None;
        let mut tick_size: Option<&'a str> = None;
        let mut bids: Option<Vec<Level>> = None;
        let mut asks: Option<Vec<Level>> = None;
        let mut seen: u32 = 0;

        while let Some(key) = self.next_field()? {
            match key {
                "event_type" => return None,
                "asset_id" => {
                    if !claim(&mut seen, 1 << 1) {
                        return None;
                    }
                    asset_id = Some(self.parse_str()?);
                }
                "timestamp" => {
                    if !claim(&mut seen, 1 << 2) {
                        return None;
                    }
                    timestamp = Some(self.parse_str()?);
                }
                "hash" => {
                    if !claim(&mut seen, 1 << 3) {
                        return None;
                    }
                    hash = self.parse_opt_str()?;
                }
                "epoch" => {
                    if !claim(&mut seen, 1 << 4) {
                        return None;
                    }
                    epoch = self.parse_opt_str()?;
                }
                "seq" => {
                    if !claim(&mut seen, 1 << 5) {
                        return None;
                    }
                    seq = self.parse_opt_u64()?;
                }
                "tick_size" => {
                    if !claim(&mut seen, 1 << 6) {
                        return None;
                    }
                    tick_size = self.parse_opt_str()?;
                }
                "bids" => {
                    if !claim(&mut seen, 1 << 7) {
                        return None;
                    }
                    bids = Some(self.parse_book_levels("book bid")?);
                }
                "asks" => {
                    if !claim(&mut seen, 1 << 8) {
                        return None;
                    }
                    asks = Some(self.parse_book_levels("book ask")?);
                }
                _ => {
                    if !self.skip_value(0) {
                        return None;
                    }
                }
            }
        }

        let timestamp_ns = parse_timestamp_ms_fast(timestamp?, "book")?;
        Some(ParsedEvent::BookSnapshot(BookSnapshotMsg {
            asset_id: asset_id?.to_owned(),
            timestamp_ns,
            hash: hash.filter(|h| !h.is_empty()).map(str::to_owned),
            sequence: parse_feed_sequence(epoch, seq),
            tick_size: tick_size
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
            bids: bids.unwrap_or_default(),
            asks: asks.unwrap_or_default(),
        }))
    }

    fn parse_price_changes_array(&mut self, grouper: &mut PriceChangeGrouper) -> Option<()> {
        if !self.eat(b'[') {
            return None;
        }
        if self.eat(b']') {
            return Some(());
        }
        loop {
            if !self.eat(b'{') {
                return None;
            }
            let mut asset_id: Option<&'a str> = None;
            let mut price_raw: Option<&'a str> = None;
            let mut size_raw: Option<&'a str> = None;
            let mut side_raw: Option<&'a str> = None;
            let mut hash_raw: Option<&'a str> = None;
            let mut epoch_raw: Option<&'a str> = None;
            let mut seq_raw: Option<u64> = None;
            let mut best_bid_raw: Option<&'a str> = None;
            let mut best_ask_raw: Option<&'a str> = None;
            let mut seen: u32 = 0;

            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.at += 1;
                return None;
            }
            loop {
                let key = self.parse_str()?;
                if !self.eat(b':') {
                    return None;
                }
                match key {
                    "asset_id" => {
                        if !claim(&mut seen, 1 << 0) {
                            return None;
                        }
                        asset_id = Some(self.parse_str()?);
                    }
                    "price" => {
                        if !claim(&mut seen, 1 << 1) {
                            return None;
                        }
                        price_raw = Some(self.parse_str()?);
                    }
                    "size" => {
                        if !claim(&mut seen, 1 << 2) {
                            return None;
                        }
                        size_raw = Some(self.parse_str()?);
                    }
                    "side" => {
                        if !claim(&mut seen, 1 << 3) {
                            return None;
                        }
                        side_raw = Some(self.parse_str()?);
                    }
                    "hash" => {
                        if !claim(&mut seen, 1 << 4) {
                            return None;
                        }
                        hash_raw = self.parse_opt_str()?;
                    }
                    "epoch" => {
                        if !claim(&mut seen, 1 << 5) {
                            return None;
                        }
                        epoch_raw = self.parse_opt_str()?;
                    }
                    "seq" => {
                        if !claim(&mut seen, 1 << 6) {
                            return None;
                        }
                        seq_raw = self.parse_opt_u64()?;
                    }
                    "best_bid" => {
                        if !claim(&mut seen, 1 << 7) {
                            return None;
                        }
                        best_bid_raw = self.parse_opt_str()?;
                    }
                    "best_ask" => {
                        if !claim(&mut seen, 1 << 8) {
                            return None;
                        }
                        best_ask_raw = self.parse_opt_str()?;
                    }
                    _ => {
                        if !self.skip_value(0) {
                            return None;
                        }
                    }
                }
                if self.eat(b',') {
                    continue;
                }
                if !self.eat(b'}') {
                    return None;
                }
                break;
            }

            let side = parse_buy_sell_side("Polymarket", side_raw?).ok()?;
            let price = parse_positive_decimal_fast(price_raw?, "price_change price")?;
            let size = parse_non_negative_decimal_fast(size_raw?, "price_change size")?;
            let best_bid = parse_reported_bbo_fast(best_bid_raw, "price_change best_bid")?;
            let best_ask = parse_reported_bbo_fast(best_ask_raw, "price_change best_ask")?;
            grouper.push(
                asset_id?, side, price, size, hash_raw, epoch_raw, seq_raw, best_bid, best_ask,
            );

            if self.eat(b',') {
                continue;
            }
            if !self.eat(b']') {
                return None;
            }
            return Some(());
        }
    }

    fn parse_price_change_rest(&mut self) -> Option<ParsedEvent> {
        let mut timestamp: Option<&'a str> = None;
        let mut grouper = PriceChangeGrouper::new(0);
        let mut has_changes = false;
        let mut seen: u32 = 0;

        while let Some(key) = self.next_field()? {
            match key {
                "event_type" => return None,
                "timestamp" => {
                    if !claim(&mut seen, 1 << 1) {
                        return None;
                    }
                    timestamp = Some(self.parse_str()?);
                }
                "price_changes" => {
                    if !claim(&mut seen, 1 << 2) {
                        return None;
                    }
                    self.parse_price_changes_array(&mut grouper)?;
                    has_changes = true;
                }
                _ => {
                    if !self.skip_value(0) {
                        return None;
                    }
                }
            }
        }

        let timestamp_ns = parse_timestamp_ms_fast(timestamp?, "price_change")?;
        if has_changes {
            grouper.set_timestamp_ns(timestamp_ns);
        }
        Some(ParsedEvent::PriceChanges(grouper.finish()))
    }

    fn parse_last_trade_price_rest(&mut self) -> Option<ParsedEvent> {
        let mut asset_id: Option<&'a str> = None;
        let mut price_raw: Option<&'a str> = None;
        let mut size_raw: Option<&'a str> = None;
        let mut side_raw: Option<&'a str> = None;
        let mut timestamp: Option<&'a str> = None;
        let mut fee_rate_bps: Option<&'a str> = None;
        let mut transaction_hash: Option<&'a str> = None;
        let mut seen: u32 = 0;

        while let Some(key) = self.next_field()? {
            match key {
                "event_type" => return None,
                "asset_id" => {
                    if !claim(&mut seen, 1 << 1) {
                        return None;
                    }
                    asset_id = Some(self.parse_str()?);
                }
                "price" => {
                    if !claim(&mut seen, 1 << 2) {
                        return None;
                    }
                    price_raw = Some(self.parse_str()?);
                }
                "size" => {
                    if !claim(&mut seen, 1 << 3) {
                        return None;
                    }
                    size_raw = Some(self.parse_str()?);
                }
                "side" => {
                    if !claim(&mut seen, 1 << 4) {
                        return None;
                    }
                    side_raw = Some(self.parse_str()?);
                }
                "timestamp" => {
                    if !claim(&mut seen, 1 << 5) {
                        return None;
                    }
                    timestamp = Some(self.parse_str()?);
                }
                "fee_rate_bps" => {
                    if !claim(&mut seen, 1 << 6) {
                        return None;
                    }
                    fee_rate_bps = self.parse_opt_str()?;
                }
                "transaction_hash" => {
                    if !claim(&mut seen, 1 << 7) {
                        return None;
                    }
                    transaction_hash = self.parse_opt_str()?;
                }
                _ => {
                    if !self.skip_value(0) {
                        return None;
                    }
                }
            }
        }

        let timestamp_ns = parse_timestamp_ms_fast(timestamp?, "last_trade_price")?;
        let side = parse_buy_sell_side("Polymarket", side_raw?).ok()?;
        let price = parse_positive_decimal_fast(price_raw?, "trade price")?;
        let size = parse_positive_decimal_fast(size_raw?, "trade size")?;
        Some(ParsedEvent::Trade(ParsedTrade {
            asset_id: asset_id?.to_owned(),
            timestamp_ns,
            side,
            price,
            size,
            trade_id: transaction_hash.unwrap_or_default().to_owned(),
            fee_rate_bps: fee_rate_bps
                .filter(|fee| !fee.is_empty())
                .map(str::to_owned),
        }))
    }

    fn parse_tick_size_change_rest(&mut self) -> Option<ParsedEvent> {
        let mut asset_id: Option<&'a str> = None;
        let mut old_tick_size: Option<&'a str> = None;
        let mut new_tick_size: Option<&'a str> = None;
        let mut seen: u32 = 0;

        while let Some(key) = self.next_field()? {
            match key {
                "event_type" => return None,
                "asset_id" => {
                    if !claim(&mut seen, 1 << 1) {
                        return None;
                    }
                    asset_id = self.parse_opt_str()?;
                }
                "old_tick_size" => {
                    if !claim(&mut seen, 1 << 2) {
                        return None;
                    }
                    old_tick_size = self.parse_opt_str()?;
                }
                "new_tick_size" => {
                    if !claim(&mut seen, 1 << 3) {
                        return None;
                    }
                    new_tick_size = self.parse_opt_str()?;
                }
                _ => {
                    if !self.skip_value(0) {
                        return None;
                    }
                }
            }
        }

        Some(ParsedEvent::TickSizeChange {
            asset_id: asset_id.unwrap_or_default().to_owned(),
            old_tick_size: old_tick_size.map(str::to_owned),
            new_tick_size: new_tick_size.map(str::to_owned),
        })
    }

    pub(in crate::polymarket) fn parse_array(&mut self) -> Option<Vec<ParsedEvent>> {
        if !self.eat(b'[') {
            return None;
        }
        if self.eat(b']') {
            return Some(Vec::new());
        }
        let remaining = self.bytes.len().saturating_sub(self.at);
        let mut events = Vec::with_capacity((remaining / 256).clamp(1, 16));
        loop {
            events.push(self.parse_event()?);
            if self.eat(b',') {
                continue;
            }
            if !self.eat(b']') {
                return None;
            }
            return Some(events);
        }
    }
}
