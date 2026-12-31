# Repository Instructions

This is a control repo: the private configuration of one
[monte](https://github.com/monad-xyz/monte) installation. It
holds no code. monte is the code; this repo says which hosts run it,
what they record, and which strategies they trade.

A control host is any machine you work from (a laptop, or a sandbox) with a
clone of this repo and of monte. There can be several; each sets
`MONTE_CONTROL_REPO` to its clone of this repo. See monte's
`docs/operations/host-roles.md` ("Control Hosts") and
`docs/operations/deployment.md`.

## Layout

```text
deploy/
  colos.csv                      the installation's colos
  rclone.conf.example            object storage credentials, template only
  hosts/<host>/
    production-host.json         how to reach and set up a prod host
    production-services.json     what it records and runs
    research-host.json           (a research host has only this)
prod/
  index.json                     every prod strategy id and its state
  strategies/NNNNN_<name>/
    strategy.json
    runtime.json
    changelog.md
    research/                    optional
```

- **A host's folder name is its alias**: any short name you call the host
  by. Colo plus a number works well (`fal0`, `fal1`, `tok0`), but nothing
  requires it. The helpers name hosts by it in
  their plans (`install release binaries on tok0 (203.0.113.12)`), and it is
  a good SSH alias too. The file name says the host's role:
  `production-host.json` for a prod host, `research-host.json` for a
  research host. Keep `host` an address, so any control host can reach it
  without your SSH config.
- The example configs use documentation addresses
  (`203.0.113.x`), a `your-org` repo URL, and `rclone.conf.example`; the
  deployment helper refuses a host config that still has any of them.
- Paths inside a host config, such as `local_rclone_config_path`, are relative
  to that host's folder.

## Secrets

- Never commit secrets: `rclone.conf`, `secrets.env`, private keys, API keys,
  database URLs, or RPC URLs that carry a key. `.gitignore` covers the usual
  names; check `git status` before committing anyway.
- Each control host keeps its own `deploy/rclone.conf` (copied from
  `rclone.conf.example`, and pointed at by `local_rclone_config_path`).
- Service secrets live on each host in `/etc/monte/monte.env`, and a
  strategy's in `secrets.env` beside its configs on the host. Neither belongs
  here.
- Wallet addresses and venue account numbers are public and may be recorded
  here, in `prod/index.json` notes.

## Deploying

Run every command from an monte checkout on a control host, with
`MONTE_CONTROL_REPO` set to this clone. The helpers read `deploy/colos.csv`
from it, refuse configs from anywhere else, and execute a plan only when the
configs it reads are committed here:

```sh
PYTHONPATH=src python3 scripts/deployment/services.py validate \
  --config "$MONTE_CONTROL_REPO/deploy/hosts/<host>/production-services.json" \
  --repo-root .

PYTHONPATH=src python3 scripts/deployment/hosts.py \
  --host-config "$MONTE_CONTROL_REPO/deploy/hosts/<host>/production-host.json" \
  --services-config "$MONTE_CONTROL_REPO/deploy/hosts/<host>/production-services.json"
```

- **Deploy only committed, pushed configs, after pulling.** A deploy installs
  the services config this clone holds, and the plan names the commit it
  came from. The helper refuses uncommitted configs; it cannot tell that a
  commit is unpushed or that another clone has newer ones.
- **Deploy a host from one control host at a time.** Nothing locks a host
  against two plans at once.
- **Validate every services config you change** with the command above, and
  review the plan (without `--execute`) before running it.
- **Keep shared settings in step.** Every prod host's services config repeats
  the service user, paths, and bucket (`user`, `group`, `repo_path`,
  `market_data_root`, `catalog_root`, `rclone_remote`). Change them in every
  host's file in the same commit.
- A research host has no services config of its own; deploy it with any prod
  host's (`--services-config`), which gives it the user and data paths.

## Colos

- One row per location you run servers in. A name is 2 to 16 lowercase
  letters or digits, starting with a letter, ideally three letters (`fal`,
  `tok`).
- **Never rename or reuse a colo that has recorded.** The name is in every
  object storage prefix, data path, and segment index row; a renamed colo
  starts an empty copy and strands the old one.
- **Record each colo on exactly one prod host.** Two hosts recording the same
  markets in one colo overwrite each other's segments.
- A services config's `colo` (and `market_stats_job.colo`) must be listed
  here; the deployment helper refuses one that is not.

## Recorded Instruments

- Each recorder's `instruments` lists the venue's native IDs (Hyperliquid
  coins, market addresses, Binance categories and symbols), never instrument
  IDs. Entry shapes: monte's `docs/architecture/market-definitions.md`.
- An entry may carry a `comment` naming the market for readers; keep one on
  every address or numeric ID.
- A change to `instruments` takes effect when the helper is re-run with
  `--execute`. Most recorders pick up their list's changes; the others need
  their unit restarted (monte's `docs/operations/deployment.md`,
  "Update a Host"). Say in the commit body which instruments start or stop.

## Strategies

`prod/README.md` has the layout, the registry entry and changelog formats, and
the workflow. In short:

- **One id per strategy, never reused.** The five-digit id is the folder's
  `NNNNN`, the `--prod-strategy-id`, and part of `runtime.json`'s
  `strategy_id`. A different instrument, venue, or separate unit of risk gets
  a new id; parameters may change under one.
- **`strategy.json` and `runtime.json` are byte-for-byte the host's copies.**
  Commit every change that is deployed, and copy back any change made on the
  host during an incident as a new version.
- **Every deployed version gets a `changelog.md` entry** in the format
  `prod/README.md` gives.
- **Don't record which binary a unit runs**, in a changelog or the registry:
  the shared `/srv/monte` build, or a release pinned under
  `/home/monte/releases/`, or moving a unit between them. A pin only runs a
  temporary release, and the commit a process ran is in its `git_commit=`
  log line, which each entry already records. Pinning or unpinning gets no
  entry of its own.
- **Update `prod/index.json` in the same commit** as any change that adds,
  retires, renames, or materially changes a strategy.
- **Run strategy simulation before merging a change**, and record the result
  or why it was skipped.
- `runtime.json` must not embed the strategy or set `strategy_path`.
- Do not commit market data, sample tables, or post-trade records; commit
  hashes or summaries.

## Research

Scripts under monte's `scripts/research/` and `examples/` find the host
to send jobs to from two variables; relative paths are in this repo. A
research host has no services config, so use a prod host's:

```sh
export MONTE_RESEARCH_TARGET_HOST_CONFIG=deploy/hosts/fal1/research-host.json
export MONTE_RESEARCH_SERVICES_CONFIG=deploy/hosts/fal0/production-services.json
```

## Keeping Up With monte

- This repo started as a copy of monte's `control-repo-example/`.
  When you update the monte a host runs, check what changed there
  (`git diff <old>..<new> -- control-repo-example/`), update every host's
  file here to match, and validate each one.
- Use the terms in monte's `docs/glossary.md` here too (colo, prod
  host, research host, control host, recorded instruments).

## Commit Messages

- Start with what the change is about, then a dash: `strategy 7 - narrow
  edge to 6 bps`, `fal0 - record SOL on OKX`, `colos - add nyc`. PR
  titles follow the same form.
- Say in the body what a deploy of the change does: which recorders restart,
  which instruments start or stop recording, which strategy restarts.
