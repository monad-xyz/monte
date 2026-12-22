#!/bin/sh
# Not a solution: the example quoter on every instrument, unattended, as a reference score.
set -eu
cd /workspace
python example_strategy.py $(python -c "import bench_env; print(' '.join(bench_env.INSTRUMENTS))")
# A changed source makes the venue compile the Signals crate, so this run covers that path.
echo '// reference run' >> signals/src/lib.rs
rb deploy strategy.json
rb start
