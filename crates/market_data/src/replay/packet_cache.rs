//! Optional cache for repeated continuous replay of a verified immutable input.
//! The caller owns and exclusively leases a directory named by the fingerprint
//! of the recordings, approval, metadata and executable. No live or random
//! access path consumes these entries.
use super::{HistoricalFeedSource, InstrumentReplayLoad, replay_windows};
use anyhow::{Result, bail, ensure};
use monte_core::{InstrumentId, Side};
use monte_feed::{
    BookSnapshot, BookUpdate, FeedBookLevel, LevelUpdate, MarketDataPacket, MarketDataUpdate as U,
    MarketDataUpdatePayload as P, MultiLevelBookUpdate, PublicTradeUpdate, SnapshotUpdate,
    TradeUpdate,
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone)]
pub(super) struct Cache {
    dir: PathBuf,
    remaining: Arc<AtomicU64>,
}

impl Cache {
    pub(super) fn configured() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("MONTE_REPLAY_CACHE_DIR")?);
        // A cache hit doesn't populate the reader's source-span log.
        if !dir.is_absolute() || std::env::var_os("MARKET_DATA_PROVENANCE_PATH").is_some() {
            return None;
        }
        let bytes = std::env::var("MONTE_REPLAY_CACHE_WRITE_BYTES")
            .ok()?
            .parse()
            .ok()?;
        // Venue-time replay starts a separate WindowReaders per feed.
        // Their combined writes must respect the same simulator budget.
        static BUDGET: std::sync::OnceLock<Arc<AtomicU64>> = std::sync::OnceLock::new();
        Some(Self {
            dir,
            remaining: BUDGET
                .get_or_init(|| Arc::new(AtomicU64::new(bytes)))
                .clone(),
        })
    }

    pub(super) fn stream(
        self,
        id: &InstrumentId,
        init: u64,
        end: u64,
        chunk: u64,
        coverage: bool,
        feed: Option<&HistoricalFeedSource>,
    ) -> Option<Stream> {
        let key = self.dir.file_name()?.to_str()?;
        let name = format!(
            "v1-{}-{init}-{end}-{chunk}-{coverage}-{:08x}",
            hex::encode(id.as_str()),
            crc32fast::hash(format!("{feed:?}").as_bytes())
        );
        let path = self.dir.join(&name);
        let identity = format!("{key}/{name}/{feed:?}\n");
        let input = File::open(&path).ok().filter(|f| {
            let mut header = vec![0; identity.len()];
            (&*f).read_exact(&mut header).is_ok() && header == identity.as_bytes()
        });
        let mut stream = Stream {
            path,
            identity,
            init,
            end,
            chunk,
            input,
            output: None,
            remaining: self.remaining,
        };
        if stream.input.is_none() {
            stream.start_write();
        }
        Some(stream)
    }
}

pub(super) struct Stream {
    path: PathBuf,
    identity: String,
    init: u64,
    end: u64,
    chunk: u64,
    input: Option<File>,
    output: Option<File>,
    remaining: Arc<AtomicU64>,
}

impl Stream {
    fn start_write(&mut self) {
        let size = self.identity.len() as u64;
        if !self.reserve(size) {
            return;
        }
        self.output = File::options()
            .create_new(true)
            .write(true)
            .open(self.path.with_extension("part"))
            .ok();
        if let Some(file) = &mut self.output
            && file.write_all(self.identity.as_bytes()).is_err()
        {
            self.discard();
        }
    }

    fn reserve(&self, n: u64) -> bool {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| b.checked_sub(n))
            .is_ok()
    }

    fn discard(&mut self) {
        if self.output.take().is_some() {
            let _ = fs::remove_file(self.path.with_extension("part"));
        }
    }

    fn append(
        &mut self,
        id: &InstrumentId,
        start: u64,
        end: u64,
        packets: &[MarketDataPacket],
    ) -> Result<()> {
        if self.output.is_none() {
            return Ok(());
        }
        let bytes = encode(packets, start, end)?;
        // Never publish a lossy representation of an unfamiliar venue update.
        ensure!(bytes.len() <= 128 * 1024 * 1024);
        ensure!(decode(&bytes, id, start, end)? == packets);
        ensure!(self.reserve(4 + bytes.len() as u64));
        let file = self.output.as_mut().unwrap();
        file.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
        file.write_all(&bytes)?;
        if end == self.end {
            file.flush()?;
            fs::rename(self.path.with_extension("part"), &self.path)?;
            self.output = None;
            eprintln!("Replay cache stored {id}");
        }
        Ok(())
    }

    fn read(
        file: &mut File,
        id: &InstrumentId,
        start: u64,
        end: u64,
    ) -> Result<Vec<MarketDataPacket>> {
        let mut len = [0; 4];
        file.read_exact(&mut len)?;
        let size = u32::from_le_bytes(len) as usize;
        ensure!(size <= 128 * 1024 * 1024);
        let mut bytes = vec![0; size];
        file.read_exact(&mut bytes)?;
        decode(&bytes, id, start, end)
    }

    pub(super) fn load(
        &mut self,
        id: &InstrumentId,
        start: u64,
        end: u64,
        source: &mut impl FnMut(u64, u64) -> Result<InstrumentReplayLoad>,
        #[cfg(feature = "profiling")] profiling_enabled: bool,
    ) -> Result<InstrumentReplayLoad> {
        if let Some(file) = &mut self.input {
            #[cfg(feature = "profiling")]
            let timer = profiling_enabled.then(std::time::Instant::now);
            if let Ok(packets) = Self::read(file, id, start, end) {
                #[cfg(feature = "profiling")]
                let mut profile = super::HistoricalReplayProfile::default();
                #[cfg(feature = "profiling")]
                if let Some(timer) = timer {
                    profile.set_enabled(true);
                    profile.record_instrument_load(timer.elapsed(), &packets);
                }
                if end == self.end {
                    eprintln!("Replay cache hit {id}");
                }
                return Ok(InstrumentReplayLoad {
                    packets,
                    #[cfg(feature = "profiling")]
                    profile,
                });
            }
            // No source state exists on hits. Reconstruct the entire prefix
            // without emitting it again before serving the damaged window.
            eprintln!("Replay cache rebuilding {id} after invalid window {start}");
            self.input = None;
            self.start_write();
            for (a, b) in replay_windows(self.init, start, self.chunk) {
                let load = source(a, b)?;
                if self.append(id, a, b, &load.packets).is_err() {
                    self.discard();
                }
            }
        }
        let load = source(start, end)?;
        if self.append(id, start, end, &load.packets).is_err() {
            self.discard();
        }
        Ok(load)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.discard();
    }
}
fn encode(packets: &[MarketDataPacket], start: u64, end: u64) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    macro_rules! put {
        ($x:expr) => {
            b.extend_from_slice(&$x.to_le_bytes())
        };
    }
    put!(start);
    put!(end);
    for p in packets {
        put!(p.timestamp());
        put!(u32::try_from(p.len())?);
        for u in p.updates() {
            for ts in [
                u.header.venue_timestamp_ns,
                u.header.source_received_timestamp_ns,
                u.header.source_sequence,
            ] {
                ensure!(ts != Some(u64::MAX));
                put!(ts.unwrap_or(u64::MAX));
            }
            match &u.payload {
                P::Snapshot(SnapshotUpdate::BookSnapshot(s)) => {
                    b.push(0);
                    for levels in [&s.bids, &s.asks] {
                        put!(u32::try_from(levels.len())?);
                        for l in levels {
                            put!(l.price);
                            put!(l.quantity());
                            put!(l.order_count.map(u64::from).unwrap_or(u64::MAX));
                        }
                    }
                }
                P::Level(LevelUpdate::MultiLevelBookUpdate(m)) => {
                    b.push(1);
                    put!(u32::try_from(m.updates.len())?);
                    for l in &m.updates {
                        b.push((l.side == Side::Buy) as u8);
                        put!(l.price);
                        put!(l.qty_after);
                    }
                }
                P::PublicTrade(PublicTradeUpdate::TradeUpdate(t)) => {
                    b.push(2);
                    b.push((t.side == Side::Buy) as u8);
                    put!(t.price);
                    put!(t.size);
                }
                _ => {
                    b.push(3);
                    let data = serde_json::to_vec(u)?;
                    put!(u32::try_from(data.len())?);
                    b.extend_from_slice(&data);
                }
            }
        }
    }
    put!(crc32fast::hash(&b));
    Ok(b)
}
fn decode(bytes: &[u8], id: &InstrumentId, start: u64, end: u64) -> Result<Vec<MarketDataPacket>> {
    ensure!(bytes.len() >= 4);
    let (mut b, crc) = bytes.split_at(bytes.len() - 4);
    ensure!(
        crc32fast::hash(b).to_le_bytes() == crc,
        "invalid cache checksum"
    );
    macro_rules! get {
        ($t:ty) => {{
            let (head, tail) = b
                .split_first_chunk()
                .ok_or_else(|| anyhow::anyhow!("short packet"))?;
            b = tail;
            <$t>::from_le_bytes(*head)
        }};
    }
    macro_rules! side {
        () => {
            match get!(u8) {
                1 => Side::Buy,
                0 => Side::Sell,
                _ => bail!("invalid side"),
            }
        };
    }
    ensure!(get!(u64) == start && get!(u64) == end);
    let mut packets = Vec::new();
    while !b.is_empty() {
        let t = get!(u64);
        let n = get!(u32) as usize;
        ensure!(n > 0 && n <= b.len() / 17);
        let mut updates = Vec::with_capacity(n);
        for _ in 0..n {
            let venue = get!(u64);
            let received = get!(u64);
            let sequence = get!(u64);
            let mut u = match get!(u8) {
                0 => {
                    let mut levels = || -> Result<_> {
                        let n = get!(u32) as usize;
                        ensure!(n <= b.len() / 24);
                        let mut v = Vec::with_capacity(n);
                        for _ in 0..n {
                            let level = FeedBookLevel::aggregate(get!(f64), get!(f64));
                            let count = get!(u64);
                            v.push(level.with_order_count(if count == u64::MAX {
                                None
                            } else {
                                Some(u32::try_from(count)?)
                            }));
                        }
                        Ok(v)
                    };
                    U::book_snapshot(BookSnapshot::new(t, id.clone(), levels()?, levels()?))
                }
                1 => {
                    let count = get!(u32) as usize;
                    ensure!(count <= b.len() / 17);
                    let mut v = Vec::with_capacity(count);
                    for _ in 0..count {
                        v.push(BookUpdate::new(t, side!(), get!(f64), 0., get!(f64)));
                    }
                    U::multi_level_book_update(id.clone(), MultiLevelBookUpdate::new(t, v))
                }
                2 => U::public_trade_update(
                    id.clone(),
                    PublicTradeUpdate::TradeUpdate(TradeUpdate::new(
                        t,
                        side!(),
                        get!(f64),
                        get!(f64),
                    )),
                ),
                3 => {
                    let len = get!(u32) as usize;
                    ensure!(len <= b.len());
                    let u: U = serde_json::from_slice(&b[..len])?;
                    ensure!(u.timestamp() == t && &u.header.instrument == id);
                    b = &b[len..];
                    u
                }
                _ => bail!("bad packet tag"),
            };
            u.header.venue_timestamp_ns = (venue != u64::MAX).then_some(venue);
            u.header.source_received_timestamp_ns = (received != u64::MAX).then_some(received);
            u.header.source_sequence = (sequence != u64::MAX).then_some(sequence);
            updates.push(u);
        }
        packets.push(MarketDataPacket::new(updates));
    }
    Ok(packets)
}

#[test]
fn packet_boundaries_and_integrity() -> Result<()> {
    let id = InstrumentId::from("LIGHTER.MONUSDCP");
    let mut trade = U::public_trade_update(
        id.clone(),
        PublicTradeUpdate::TradeUpdate(TradeUpdate::new(55, Side::Buy, 1., 2.)),
    );
    trade.header.venue_timestamp_ns = Some(51);
    trade.header.source_received_timestamp_ns = Some(53);
    let delta = U::multi_level_book_update(
        id.clone(),
        MultiLevelBookUpdate::new(55, vec![BookUpdate::new(55, Side::Sell, 3., 0., 1.)]),
    );
    let packets = vec![
        MarketDataPacket::book_snapshot(BookSnapshot::new(
            43,
            id.clone(),
            vec![FeedBookLevel::aggregate(1., 2.).with_order_count(Some(2))],
            Vec::<FeedBookLevel>::new(),
        )),
        MarketDataPacket::new(vec![trade, delta]),
    ];
    let mut bytes = encode(&packets, 0, 60)?;
    assert_eq!(decode(&bytes, &id, 0, 60)?, packets);
    assert!(decode(&bytes[..bytes.len() - 1], &id, 0, 60).is_err());
    bytes[3] ^= 1;
    assert!(decode(&bytes, &id, 0, 60).is_err());
    assert!(decode(&encode(&[], 0, 60)?, &id, 0, 60)?.is_empty());
    Ok(())
}

#[test]
fn publish_only_complete_streams_and_restore_continuation() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("monte-cache-{}", rand::random::<u64>()));
    fs::create_dir(&dir)?;
    let id = InstrumentId::from("LIGHTER.MONUSDCP");
    let open = |limit| {
        Cache {
            dir: dir.clone(),
            remaining: Arc::new(AtomicU64::new(limit)),
        }
        .stream(&id, 0, 120, 60, true, None)
        .unwrap()
    };
    let mut calls = Vec::new();
    let mut run = |stream: &mut Stream, start| {
        stream.load(
            &id,
            start,
            start + 60,
            &mut |a, b| {
                calls.push((a, b));
                Ok(InstrumentReplayLoad {
                    packets: vec![MarketDataPacket::book_snapshot(BookSnapshot::new(
                        a,
                        id.clone(),
                        Vec::<FeedBookLevel>::new(),
                        Vec::<FeedBookLevel>::new(),
                    ))],
                    #[cfg(feature = "profiling")]
                    profile: Default::default(),
                })
            },
            #[cfg(feature = "profiling")]
            false,
        )
    };
    let mut stream = open(0);
    run(&mut stream, 0)?;
    run(&mut stream, 60)?;
    assert!(!stream.path.exists());
    let mut partial = open(4096);
    run(&mut partial, 0)?;
    assert!(!partial.path.exists());
    drop(partial);
    let mut writer = open(4096);
    run(&mut writer, 0)?;
    run(&mut writer, 60)?;
    let bytes = fs::read(&writer.path)?;
    fs::write(&writer.path, &bytes[..bytes.len() - 1])?;
    let mut repair = open(4096);
    run(&mut repair, 0)?;
    run(&mut repair, 60)?;
    assert_eq!(fs::read(&writer.path)?, bytes);
    let mut hit = open(0);
    run(&mut hit, 0)?;
    run(&mut hit, 60)?;
    assert_eq!(
        calls,
        [
            (0, 60),
            (60, 120),
            (0, 60),
            (0, 60),
            (60, 120),
            (0, 60),
            (60, 120)
        ]
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}
