//! Engine.IO v4 / Socket.IO v4 wire parsing for Pendle's Limit Order Book
//! (`PENDLELOB`).
//!
//! Pendle's Socket.IO server (`/pendle-v2` namespace) pushes the full book of
//! limit orders (`includeAmm = false`) every few seconds as:
//! `42/pendle-v2,["order-book",{"longYieldEntries":[...],"shortYieldEntries":[...]}]`.
//!
//! Entries are kept as Pendle sent them: no price, merging, sorting or
//! skipping, so the archive can be interpreted later.

use anyhow::{Context, Result, bail};
use monte_venues::pendle_lob::{SOCKET_IO_NAMESPACE, VENUE};
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};

/// Parsed Engine.IO v4 / Socket.IO v4 frame from Pendle's WebSocket.
pub(super) enum WireFrame<'a> {
    /// Engine.IO open packet (`0{...}`).
    Open {
        ping_interval_ms: u64,
        ping_timeout_ms: u64,
    },
    /// Engine.IO close packet (`1`).
    Close,
    /// Engine.IO server ping (`2`); client must reply `"3"`.
    Ping,
    /// Engine.IO pong (`3`) or noop (`6`) or benign control frame.
    Ignored,
    /// Socket.IO namespace connect confirmation (`40/pendle-v2,{...}`).
    NamespaceConnected,
    /// Socket.IO namespace disconnect (`41/pendle-v2...`).
    NamespaceDisconnected,
    /// Socket.IO namespace connect error (`44/pendle-v2...`).
    NamespaceError(&'a str),
    /// Socket.IO `"order-book"` snapshot event (`42/pendle-v2,["order-book",{...}]`).
    OrderBook(Book),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineIoOpen {
    ping_interval: u64,
    ping_timeout: u64,
}

// Serde also accepts positional arrays for named structs. Require named
// fields on the wire so an array cannot masquerade as a book or a level.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

/// One `order-book` message. A side is `None` when Pendle left it out.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Book {
    #[serde(default, deserialize_with = "present_array")]
    pub(super) long_yield_entries: Option<Vec<BookEntry>>,
    #[serde(default, deserialize_with = "present_array")]
    pub(super) short_yield_entries: Option<Vec<BookEntry>>,
}

// Missing sides are allowed. A present side must be an array, even when empty.
fn present_array<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<BookEntry>>, D::Error> {
    let entries: Vec<Object<BookEntry>> = Vec::deserialize(deserializer)?;
    Ok(Some(
        entries.into_iter().map(|Object(entry)| entry).collect(),
    ))
}

/// One level of Pendle's book, in Pendle's own fields. Amounts are integers in
/// raw token units.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BookEntry {
    #[serde(default)]
    pub(super) implied_apy: Option<f64>,
    #[serde(deserialize_with = "raw_amount")]
    pub(super) py_size: String,
    #[serde(deserialize_with = "raw_amount")]
    pub(super) notional_size: String,
    #[serde(default, deserialize_with = "optional_raw_amount")]
    pub(super) incentive_qualified_py_size: Option<String>,
}

fn raw_amount<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    check_raw_amount(String::deserialize(deserializer)?)
}

fn optional_raw_amount<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(check_raw_amount)
        .transpose()
}

fn check_raw_amount<E: serde::de::Error>(raw: String) -> Result<String, E> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(E::custom(format!("{raw:?} is not a raw token amount")));
    }
    Ok(raw)
}

/// Parse one Engine.IO v4 / Socket.IO v4 text frame.
pub(super) fn parse_wire_frame(text: &str) -> Result<WireFrame<'_>> {
    let Some(first) = text.as_bytes().first().copied() else {
        return Ok(WireFrame::Ignored);
    };
    match first {
        b'0' => {
            let open: EngineIoOpen = serde_json::from_str(&text[1..])
                .with_context(|| format!("bad {VENUE} Engine.IO open frame: {text}"))?;
            Ok(WireFrame::Open {
                ping_interval_ms: open.ping_interval,
                ping_timeout_ms: open.ping_timeout,
            })
        }
        b'1' => Ok(WireFrame::Close),
        b'2' => Ok(WireFrame::Ping),
        b'3' | b'6' => Ok(WireFrame::Ignored),
        b'4' => parse_socket_io_frame(&text[1..]),
        _ => Ok(WireFrame::Ignored),
    }
}

fn parse_socket_io_frame(rest: &str) -> Result<WireFrame<'_>> {
    let Some(sio_type) = rest.as_bytes().first().copied() else {
        return Ok(WireFrame::Ignored);
    };
    let after_type = rest.get(1..).context("non-ASCII Socket.IO packet type")?;
    match sio_type {
        b'0' => {
            if after_type.starts_with(SOCKET_IO_NAMESPACE) {
                Ok(WireFrame::NamespaceConnected)
            } else {
                Ok(WireFrame::Ignored)
            }
        }
        b'1' => {
            if after_type.is_empty() || after_type.starts_with(SOCKET_IO_NAMESPACE) {
                Ok(WireFrame::NamespaceDisconnected)
            } else {
                Ok(WireFrame::Ignored)
            }
        }
        b'4' => Ok(WireFrame::NamespaceError(after_type)),
        b'2' => {
            // Strip `/pendle-v2,` namespace prefix (and any optional numeric ack id).
            let Some(after_ns) = after_type.strip_prefix(SOCKET_IO_NAMESPACE) else {
                return Ok(WireFrame::Ignored);
            };
            let Some(after_comma) = after_ns.strip_prefix(',') else {
                bail!("bad {VENUE} Socket.IO event frame missing comma: 4{rest}");
            };
            let json_start = after_comma
                .find('[')
                .ok_or_else(|| anyhow::anyhow!("bad {VENUE} Socket.IO event payload: 4{rest}"))?;
            let json = &after_comma[json_start..];
            parse_socket_io_event(json)
        }
        _ => Ok(WireFrame::Ignored),
    }
}

fn parse_socket_io_event(json: &str) -> Result<WireFrame<'_>> {
    // Fast single-pass check: `["order-book",{...}]` without allocating an intermediate Value.
    let trimmed = json.trim_start();
    let Some(after_bracket) = trimmed.strip_prefix('[') else {
        bail!("bad {VENUE} Socket.IO event array: {json}");
    };
    let after_bracket = after_bracket.trim_start();
    if let Some(after_name) = after_bracket.strip_prefix("\"order-book\"") {
        let after_name = after_name.trim_start();
        let Some(after_comma) = after_name.strip_prefix(',') else {
            bail!("bad {VENUE} order-book event missing payload: {json}");
        };
        let payload_and_close = after_comma.trim_end();
        let Some(payload_json) = payload_and_close.strip_suffix(']') else {
            bail!("bad {VENUE} order-book event missing closing bracket: {json}");
        };
        let Object(book): Object<Book> = serde_json::from_str(payload_json)
            .with_context(|| format!("bad {VENUE} order-book payload: {json}"))?;
        if book.long_yield_entries.is_none() && book.short_yield_entries.is_none() {
            bail!("{VENUE} order-book payload contains neither side");
        }
        return Ok(WireFrame::OrderBook(book));
    }
    Ok(WireFrame::Ignored)
}

/// Build the Engine.IO / Socket.IO namespace connect packet (`/pendle-v2`).
pub(super) fn namespace_connect_packet() -> String {
    format!("40{SOCKET_IO_NAMESPACE},")
}

/// Build the Socket.IO subscribe packet for one market room.
pub(super) fn subscribe_packet(room: &str) -> String {
    format!("42{SOCKET_IO_NAMESPACE},[\"subscribe\",\"{room}\"]")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MONAD_SUSDE_FRAME: &str = concat!(
        "42/pendle-v2,[\"order-book\",{",
        "\"longYieldEntries\":[",
        "{\"impliedApy\":0.0477,\"pySize\":\"1456517223047010558698725\",\"notionalSize\":\"1448618664617748231694101\",\"incentiveQualifiedPySize\":\"1456517223047010558698725\"},",
        "{\"impliedApy\":0.04765,\"pySize\":\"184641172216517523197836\",\"notionalSize\":\"183640757660965565076994\",\"incentiveQualifiedPySize\":\"184641172216517523197836\"}",
        "],",
        "\"shortYieldEntries\":[",
        "{\"impliedApy\":0.05149,\"pySize\":\"1713086193170461909080165\",\"notionalSize\":\"1703078001140680092114863\",\"incentiveQualifiedPySize\":\"1713086193170461909080165\"},",
        "{\"impliedApy\":0.052,\"pySize\":\"253686733079023228189270\",\"notionalSize\":\"252190372823779383864058\",\"incentiveQualifiedPySize\":\"253686733079023228189270\"}",
        "]}]"
    );

    #[test]
    fn parses_engine_io_and_socket_io_control_frames() {
        let open = parse_wire_frame(
            r#"0{"sid":"abc","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":16384}"#,
        )
        .unwrap();
        assert!(matches!(
            open,
            WireFrame::Open {
                ping_interval_ms: 25_000,
                ping_timeout_ms: 20_000
            }
        ));
        assert!(matches!(parse_wire_frame("1").unwrap(), WireFrame::Close));
        assert!(matches!(parse_wire_frame("2").unwrap(), WireFrame::Ping));
        assert!(matches!(parse_wire_frame("3").unwrap(), WireFrame::Ignored));
        assert!(matches!(
            parse_wire_frame(r#"40/pendle-v2,{"sid":"xyz"}"#).unwrap(),
            WireFrame::NamespaceConnected
        ));
        assert!(matches!(
            parse_wire_frame("41/pendle-v2").unwrap(),
            WireFrame::NamespaceDisconnected
        ));
        assert!(matches!(
            parse_wire_frame(r#"44/pendle-v2,{"message":"unauthorized"}"#).unwrap(),
            WireFrame::NamespaceError(_)
        ));
        assert_eq!(namespace_connect_packet(), "40/pendle-v2,");
        assert_eq!(
            subscribe_packet("market:143-0xabc:order-book:precision-3"),
            r#"42/pendle-v2,["subscribe","market:143-0xabc:order-book:precision-3"]"#
        );
    }

    fn book(json: &str) -> Result<Book> {
        match parse_wire_frame(&format!(r#"42/pendle-v2,["order-book",{json}]"#))? {
            WireFrame::OrderBook(book) => Ok(book),
            _ => panic!("expected an order-book frame"),
        }
    }

    #[test]
    fn keeps_every_entry_as_pendle_sent_it() {
        let WireFrame::OrderBook(sample) = parse_wire_frame(SAMPLE_MONAD_SUSDE_FRAME).unwrap()
        else {
            panic!("expected an order-book frame");
        };
        let long = sample.long_yield_entries.unwrap();
        assert_eq!(long.len(), 2);
        assert_eq!(long[0].implied_apy, Some(0.0477));
        assert_eq!(long[0].py_size, "1456517223047010558698725");
        assert_eq!(long[0].notional_size, "1448618664617748231694101");
        assert_eq!(
            long[0].incentive_qualified_py_size.as_deref(),
            Some("1456517223047010558698725")
        );
        assert_eq!(
            sample.short_yield_entries.unwrap()[1].implied_apy,
            Some(0.052)
        );

        // Repeated rates, zero sizes, and a notional at or above the size all
        // stay, in order. So does an amount too large for 128 bits.
        let huge = "9".repeat(70);
        let odd = book(&format!(
            r#"{{"longYieldEntries":[
                {{"impliedApy":0.05,"pySize":"2","notionalSize":"1"}},
                {{"impliedApy":0.05,"pySize":"0","notionalSize":"0"}},
                {{"impliedApy":-0.01,"pySize":"100","notionalSize":"101"}},
                {{"impliedApy":0,"pySize":"{huge}","notionalSize":"7"}}
            ]}}"#
        ))
        .unwrap();
        assert!(
            odd.short_yield_entries.is_none(),
            "a missing side is not an empty one"
        );
        let sizes: Vec<_> = odd
            .long_yield_entries
            .unwrap()
            .into_iter()
            .map(|entry| (entry.implied_apy.unwrap(), entry.py_size))
            .collect();
        assert_eq!(
            sizes,
            [
                (0.05, "2".to_owned()),
                (0.05, "0".to_owned()),
                (-0.01, "100".to_owned()),
                (0.0, huge),
            ]
        );
    }

    #[test]
    fn optional_fields_may_be_missing_but_not_malformed() {
        let sparse = book(
            r#"{"shortYieldEntries":[
                {"pySize":"2","notionalSize":"1"},
                {"impliedApy":null,"pySize":"2","notionalSize":"1","incentiveQualifiedPySize":null}
            ]}"#,
        )
        .unwrap();
        for entry in sparse.short_yield_entries.unwrap() {
            assert_eq!(entry.implied_apy, None);
            assert_eq!(entry.incentive_qualified_py_size, None);
        }
        for bad in [
            r#"{"pySize":"notanumber","notionalSize":"1"}"#,
            r#"{"pySize":"","notionalSize":"1"}"#,
            r#"{"pySize":"-2","notionalSize":"1"}"#,
            r#"{"pySize":"2","notionalSize":"1.5"}"#,
            r#"{"pySize":"2"}"#,
            r#"{"impliedApy":"0.05","pySize":"2","notionalSize":"1"}"#,
            r#"{"pySize":"2","notionalSize":"1","incentiveQualifiedPySize":"x"}"#,
        ] {
            assert!(
                book(&format!(r#"{{"longYieldEntries":[{bad}]}}"#)).is_err(),
                "{bad}"
            );
        }
    }
}
