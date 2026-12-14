// A strategy's funds: each wallet's deposit value and balances, the MON it
// holds for gas and how long that lasts. Balances are read by the strategy
// every 30 s; one that failed or is older than 90 s shows as unavailable
// rather than as a number that may no longer be true.

import { DataTable, EmptyState, Tag } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { gasBalance, gasLevel, gasRunwayMs, walletState, wallets, type WalletState } from "../../lib/health.ts";
import { dataNow, gasRate } from "../../lib/store.ts";
import type { Strategy, Wallet } from "../../lib/types.ts";
import { MarketName } from "../assets/MarketIdentity.tsx";
import "./funds.css";

const EXPLORER = "https://monadscan.com/address/";

function stateNote(wallet: Wallet, ws: WalletState): string {
  const at = Number(wallet.updated_unix_ms);
  if (ws.reason === "ok") return `Read ${f.clock(at)} UTC`;
  if (ws.reason === "waiting") return "Waiting for the first read";
  const last = ws.ageMs != null ? `last read ${f.age(ws.ageMs)}` : "never read";
  return ws.reason === "error" ? `Read failed: ${wallet.error} (${last})` : `Not read for over 90 s (${last})`;
}

function Amount({ ws, children }: { ws: WalletState; children: string }) {
  return ws.available ? <>{children}</> : <span className="funds__na" data-tip={`Last value ${children}`}>unavailable</span>;
}

/** Gas left and how long it lasts at the current rate, toned by how soon it runs out. */
export function GasLine({ strategy }: { strategy: Strategy }) {
  const balance = gasBalance(strategy, dataNow());
  if (balance == null) return null;
  const runway = gasRunwayMs(balance, gasRate(strategy.strategy_id));
  const level = gasLevel(runway);
  const tone = level === "critical" || level === "warning" ? `${level}-text` : "";
  return (
    <span className="funds__gas">
      <b className={tone}>{f.fixed(balance, 2)} MON</b>
      <span className="muted">
        {runway == null ? "not spending now" : runway <= 0 ? "empty" : `≈ ${f.duration(runway)} at the current rate`}
      </span>
    </span>
  );
}

/** Every wallet in full: for the Orders section. */
export function FundsCard({ strategy }: { strategy: Strategy }) {
  const list = wallets(strategy);
  const t = dataNow();
  if (!list.length) return <EmptyState icon="wallet" title="No wallet reported">Strategies without a signing key cannot report one.</EmptyState>;
  return (
    <div className="funds">
      {list.map(wallet => {
        const ws = walletState(wallet, t);
        const deposit = wallet.deposit_value;
        return (
          <section key={`${wallet.address}|${wallet.instrument ?? ""}`} className="funds__wallet">
            <dl className="funds__facts">
              <div>
                <dt>Wallet</dt>
                <dd>
                  <a className="mono" href={`${EXPLORER}${wallet.address}`} target="_blank" rel="noopener noreferrer" data-tip={wallet.address}>
                    {f.shortHash(wallet.address)}
                  </a>
                  {wallet.instrument ? <MarketName instrument={wallet.instrument} size="sm" /> : null}
                </dd>
              </div>
              {deposit ? (
                <div>
                  <dt>Deposit value</dt>
                  <dd><Amount ws={ws}>{`${f.fixed(deposit.amount, 2)} ${deposit.currency}`}</Amount></dd>
                </div>
              ) : null}
              {wallet.native_balance != null ? (
                <div>
                  <dt>MON for gas</dt>
                  <dd><Amount ws={ws}>{`${f.fixed(wallet.native_balance, 2)} MON`}</Amount></dd>
                </div>
              ) : null}
              <div>
                <dt>Balances</dt>
                <dd>{ws.available ? <span className="muted">{stateNote(wallet, ws)}</span> : <Tag tone="warning">{stateNote(wallet, ws)}</Tag>}</dd>
              </div>
            </dl>
            <DataTable
              label="Wallet balances"
              dense
              rows={wallet.balances ?? []}
              rowKey={b => `${b.asset}|${b.kind}`}
              empty={<EmptyState title="No balances reported" />}
              columns={[
                { key: "asset", header: "Asset", render: b => b.asset },
                { key: "kind", header: "Kind", render: b => <span className="muted">{String(b.kind ?? "").replace(/_/g, " ")}</span> },
                { key: "amount", header: "Amount", align: "right", render: b => <Amount ws={ws}>{f.fixed(b.amount, 2)}</Amount> },
              ]}
            />
          </section>
        );
      })}
      <p className="funds__note muted">
        Account balances, not funds set aside for this strategy. Deposit value is base deposits at the PnL mark plus quote
        deposits; on perpetual venues it is collateral only.
      </p>
    </div>
  );
}

/** Deposit value and gas at a glance: for the side panel. */
export function FundsSummary({ strategy }: { strategy: Strategy }) {
  const list = wallets(strategy);
  const t = dataNow();
  if (!list.length) return <EmptyState size="inline" title="No wallet reported" />;
  return (
    <div className="funds-summary">
      {list.map(wallet => {
        const ws = walletState(wallet, t);
        const deposit = wallet.deposit_value;
        return (
          <div key={`${wallet.address}|${wallet.instrument ?? ""}`} className="rail__kv">
            <span>{wallet.instrument ? <MarketName instrument={wallet.instrument} size="sm" /> : f.shortHash(wallet.address)}</span>
            <b>{deposit ? <Amount ws={ws}>{`${f.compact(deposit.amount)} ${deposit.currency}`}</Amount> : <span className="muted">—</span>}</b>
          </div>
        );
      })}
      <GasLine strategy={strategy} />
    </div>
  );
}
