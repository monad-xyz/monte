# Global Position

When a Strategy trades the same asset (or correlated instruments) across
multiple venues, opposite positions hedge directional price risk while
same-direction positions compound it. For example, holding `+1,000 MON` on spot
and `-1,000 MON` on a perpetual is net flat to MON's price, whereas `+1,000 MON`
on both venues doubles your exposure — so Actors need a combined net position,
not just their own venue's inventory.

- **A global position projector converts every instrument's position into an
  equivalent position in each configured instrument,** so an Actor can react
  to the Strategy's total inventory, not just its own instrument's.
- **It is optional.** Without `global_position_projector`, an Actor uses only
  `instrument_position`, and setting any other global-position parameter fails
  config validation.
- **Global skew follows the same rules as local skew and adds to it.** The
  two are independent: they can widen opposite sides, and either limit can
  stop a side.
- **`global_iterations_max` is a second hard side limit,** counted in
  iterations of this Actor's `quantity`.
- **`LinearProjector` converts with one weight per instrument:**
  `projected_position[i] = dot(weights, positions) / weights[i]`.

Read [Actors](README.md) first for local edge, skew, and limits. Related:
[Quoter](quoter.md), [Aggressor](aggressor.md).

## Contents

- [LinearProjector](#linearprojector)
- [Global Skew](#global-skew)
- [Python Construction](#python-construction)
- [Parameters](#parameters)

## LinearProjector

`LinearProjector` assigns a linear weight to each instrument:

- `instruments`: instrument IDs.
- `weights`: conversion weights, the same length as `instruments`.

```text
weighted_position      = dot(weights, positions)
projected_position[i]  = weighted_position / weights[i]
```

Example: a Strategy trades MON and a hypothetical `BIGMON` worth 100 MON.

```python
from monte.strategy import LinearProjector

global_position_projector = LinearProjector(
    instruments=["KURU2.MONUSDC", "EXCH.BIGMONUSD"],
    weights=[1, 100],
)
```

With positions `+1000 MON` and `-9 BIGMON`, `weighted_position = 1000 * 1 +
-9 * 100 = 100`, so the projected positions are `[100, 1]`.

Projectors have deterministic keys, computed from their inputs the same way
Signal keys are, so equivalent configs share a key.

## Global Skew

```text
global_position = global_position_projector.get(global_position_projector_output_index)
global_iterations = abs(global_position) / quantity
```

- **Same rules as local skew**, using the global parameters below and the sign
  of `global_position`.
- **Added to local skew** in the edge formula as `skew_global_bid` and
  `skew_global_ask`; see
  [Edge And Position Skew](README.md#edge-and-position-skew).
- **Independent of local skew.** A long instrument position and a short global
  position put the local entry skew on the bid and the global entry skew on
  the ask. Either limit can stop a side.
- **Usually larger than local skew** when trading several instruments, because
  net directional price risk across venues dominates the risk of rebalancing
  per-venue inventory or margin.

## Python Construction

- **Pass the projector object** to each Actor (recommended): the helper infers
  `global_position_projector_output_index` from the Actor's instrument.
  Quoters and Aggressors take the same parameters.
- You can also pass `global_position_projector.id` as a string and set
  `global_position_projector_output_index` explicitly.

```python
kuru2_quoter = Quoter(
    valuation=fair_value,
    instrument="KURU2.MONUSDC",
    quantity=1_000,
    iterations_widen=50,
    iterations_max=100,
    baseline_edge_bps=3,
    prop_skew_entry=0.1,
    prop_skew_exit=0,
    prop_maintain=0.1,
    global_iterations_widen=5,
    global_iterations_max=10,
    prop_skew_global_entry=0.2,
    prop_skew_global_exit=0.1,
    global_position_projector=global_position_projector,
)
```

The [two-instrument example](../strategies/config.md#example-two-instruments)
shows a full Strategy.

## Parameters

| Parameter | Effect |
| --- | --- |
| `global_position_projector` | The projector (object or id). |
| `global_position_projector_output_index` | Which projector output is this Actor's global position. Inferred when the projector is passed as an object. |
| `global_iterations_max` | Global position, in iterations of this Actor's `quantity`, at which the side that grows it stops, in addition to `iterations_max`. An Aggressor's global skew reaches full effect here. |
| `global_iterations_max_with_inflights` | Aggressor only, default `global_iterations_max`: stops the side once the global position plus this Actor's in-flight IOCs on it reaches this. At least `global_iterations_max`. |
| `global_iterations_widen` | Quoter only: where global skew reaches full effect and the global widen starts. Needs `global_iterations_max >= global_iterations_widen > 0`. |
| `prop_skew_global_entry` | Widen the side that increases global position. |
| `prop_skew_global_exit` | Tighten the side that reduces global position. |
| `prop_skew_global_entry_widen` | Quoter only, default `0`: extra widening of that side from `global_iterations_widen` on. |
