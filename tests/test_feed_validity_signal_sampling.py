"""Sample the book-derived Signals over a minute in which a feed goes quiet.

`COINBASE.MONUSD` on 2026-12-04 pauses for up to 1.1 s several times between
15:13:19 and 15:13:46 GMT. The book-derived Signals (`Midpoint`, `Microprice`,
`BookField`, `PriceForSize`, `PriceForNotional`, `PriceForRestingQuantity`)
and a time lookahead on the midpoint are sampled on a 250 ms clock, so rows
fall inside each pause, and on every BBO price change, so a row follows the
packet that ends one. This fixture pins what those Signals show through a
pause when nothing marks the feed stale, so a change to how feed validity
reaches a Signal, or to whether signal sampling marks a silent feed, shows
here.
"""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    BookSampler,
    ClockSampler,
    SignalSampling,
    SignalSamplingSpec,
    TimeLookahead,
)
from monte.signals import (
    Microprice,
    Midpoint,
    PriceForNotional,
    PriceForRestingQuantity,
    PriceForSize,
)
from tests.signal_sampling_fixture import assert_matches_fixture
from tests.venue_sampling import book_level_fields

FIXTURES = Path(__file__).parent / "fixtures"
INSTRUMENT = "COINBASE.MONUSD"
INIT_TS = "2026-12-04T15:12:50 GMT"
START_TS = "2026-12-04T15:13:00 GMT"
END_TS = "2026-12-04T15:14:00 GMT"


def sample_book_signals(output_path: Path, feed_settings: dict | None = None) -> None:
    midpoint = Midpoint(INSTRUMENT)
    signals = [
        *book_level_fields(INSTRUMENT),
        midpoint,
        Microprice(INSTRUMENT, exclude_own_orders=True),
        PriceForSize(INSTRUMENT, target_qty=100_000, max_depth_bps=100),
        PriceForNotional(INSTRUMENT, target_notional=1_000, max_depth_bps=100),
        PriceForRestingQuantity(INSTRUMENT, max_depth_bps=20, levels=2),
    ]
    spec = SignalSamplingSpec(
        signals=signals,
        output_signals=signals,
        lookaheads=[TimeLookahead(midpoint, 1.0)],
        samplers=[
            ClockSampler(interval_ms=250),
            BookSampler(INSTRUMENT, bbo_price_only=True),
        ],
        init_ts=INIT_TS,
        start_ts=START_TS,
        end_ts=END_TS,
        output_path=str(output_path),
        output_format="csv",
        feed_settings=feed_settings,
    )
    SignalSampling.run(spec, env={"MARKET_DATA_ROOT": FIXTURES / "market_data"})


class FeedValiditySignalSamplingTests(unittest.TestCase):
    def test_book_signals_through_a_quiet_feed(self) -> None:
        with TemporaryDirectory() as directory:
            output = Path(directory) / "samples.csv"
            sample_book_signals(output)
            assert_matches_fixture(
                self,
                output.read_text(),
                FIXTURES / "coinbase_monusd_feed_validity_2026-12-04_151300_151400.csv",
                min_rows=240,
            )


if __name__ == "__main__":
    unittest.main()
