// Money's Ledger page (/money/ledger, admins): the Bank's own books, from /money/api/ledger.
// One page, three views, by the query string:
//   (none)                    the trial balance, one block per currency (?as_of=YYYY-MM-DD:
//                             at the end of that day)
//   ?account=GL:…             a GL account's lines, newest first (?from, ?to, ?before)
//   ?customers=deposits|cards the customer accounts behind a rolled-up row (?as_of)
// Moving between them stays in the page, without loading it again.
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearchParams } from "react-router";
import { api } from "../api/client";
import type { CustomersView } from "../api/generated/CustomersView";
import type { LedgerView } from "../api/generated/LedgerView";
import type { LinesView } from "../api/generated/LinesView";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money";
const PAGE = `${BASE}/ledger`;

function qs(params: Record<string, string | undefined>) {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v) q.set(k, v);
  const s = q.toString();
  return s ? `?${s}` : "";
}

export function Ledger() {
  const [params] = useSearchParams();
  const account = params.get("account") ?? "";
  const customers = params.get("customers") ?? "";
  const asOf = params.get("as_of") ?? "";
  return (
    <Layout base={BASE} title="Ledger · Money">
      {account ? (
        <AccountLines
          account={account}
          from={params.get("from") ?? ""}
          to={params.get("to") ?? ""}
          before={params.get("before") ?? ""}
        />
      ) : customers ? (
        <Customers kind={customers} asOf={asOf} />
      ) : (
        <TrialBalance asOf={asOf} />
      )}
    </Layout>
  );
}

function Back({ asOf }: { asOf?: string }) {
  return (
    <p>
      <Link to={`${PAGE}${qs({ as_of: asOf })}`}>&larr; Trial balance</Link>
    </p>
  );
}

function TrialBalance({ asOf }: { asOf: string }) {
  const navigate = useNavigate();
  const { data, error } = useQuery({
    queryKey: ["ledger", asOf],
    queryFn: () => api.get<LedgerView>(`${BASE}/api/ledger${qs({ as_of: asOf })}`),
  });
  if (error) return <ErrorCard error={error} back={{ href: PAGE, label: "the ledger" }} />;
  return (
    <>
      <h1>Ledger</h1>
      <p className="muted">
        The Bank's own books: every GL account's balance, customers' deposits and cards each
        rolled up into one line. A debit is what the Bank holds or has spent (cash, nostros,
        expenses, what card holders owe); a credit is what it owes or has earned. Each
        currency's debits equal its credits.
      </p>
      <form
        className="as-of"
        onSubmit={(e) => {
          e.preventDefault();
          const v = new FormData(e.currentTarget).get("as_of");
          navigate(`${PAGE}${qs({ as_of: typeof v === "string" ? v : "" })}`);
        }}
      >
        <label>
          As of the end of{" "}
          <input type="date" name="as_of" defaultValue={asOf} max={data?.latest_day} key={asOf} />
        </label>{" "}
        <button type="submit" className="secondary">
          Show
        </button>{" "}
        {asOf && <Link to={PAGE}>Now</Link>}
      </form>
      {!data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <p>
            <strong>{data.as_of_label}</strong>
            {!data.day_closed && (
              <span className="muted"> · that day isn't closed yet, so its interest isn't in</span>
            )}
          </p>
          {data.blocks.length === 0 && <p className="muted">Nothing has been posted yet.</p>}
          {data.blocks.map((b) => (
            <section key={b.currency} className="card flush" aria-label={`${b.currency} trial balance`}>
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>{b.currency}</th>
                      <th className="num">Accounts</th>
                      <th className="num">Lines</th>
                      <th className="num">Debit</th>
                      <th className="num">Credit</th>
                    </tr>
                  </thead>
                  <tbody>
                    {b.rows.map((r) => (
                      <tr key={r.account}>
                        <td>
                          <Link
                            to={`${PAGE}${
                              r.is_customers
                                ? qs({ customers: r.account, as_of: data.as_of })
                                : qs({ account: r.account, to: data.as_of })
                            }`}
                          >
                            {r.label}
                          </Link>
                          {!r.is_customers && <code className="muted"> {r.account}</code>}
                        </td>
                        <td className="num">{r.accounts}</td>
                        <td className="num">{r.lines}</td>
                        <td className="num nowrap">{r.debit}</td>
                        <td className="num nowrap">{r.credit}</td>
                      </tr>
                    ))}
                  </tbody>
                  <tfoot>
                    <tr className="total">
                      <th colSpan={3}>
                        Total{" "}
                        {b.balanced ? (
                          <span className="badge ok">balanced</span>
                        ) : (
                          <span className="badge bad">out of balance</span>
                        )}
                      </th>
                      <td className="num nowrap">{b.total_debit}</td>
                      <td className="num nowrap">{b.total_credit}</td>
                    </tr>
                  </tfoot>
                </table>
              </div>
            </section>
          ))}
        </>
      )}
    </>
  );
}

function AccountLines({ account, from, to, before }: { account: string; from: string; to: string; before: string }) {
  const navigate = useNavigate();
  const { data, error } = useQuery({
    queryKey: ["ledger-lines", account, from, to, before],
    queryFn: () => api.get<LinesView>(`${BASE}/api/ledger/lines${qs({ account, from, to, before })}`),
  });
  if (error) {
    return (
      <>
        <Back />
        <ErrorCard error={error} back={{ href: PAGE, label: "the trial balance" }} />
      </>
    );
  }
  return (
    <>
      <Back asOf={to} />
      <h1>
        {data?.label ?? account} <code className="muted">{account}</code>
      </h1>
      {data && (
        <p>
          Balance{to ? ` at the end of ${to}` : ""}: <strong>{data.balances.join(" · ") || "nothing posted"}</strong>
        </p>
      )}
      <form
        className="as-of"
        onSubmit={(e) => {
          e.preventDefault();
          const f = new FormData(e.currentTarget);
          const s = (k: string) => {
            const v = f.get(k);
            return typeof v === "string" ? v : "";
          };
          navigate(`${PAGE}${qs({ account, from: s("from"), to: s("to") })}`);
        }}
      >
        <label>
          From <input type="date" name="from" defaultValue={from} key={`f${from}`} />
        </label>{" "}
        <label>
          to <input type="date" name="to" defaultValue={to} key={`t${to}`} />
        </label>{" "}
        <button type="submit" className="secondary">
          Show
        </button>
      </form>
      <section className="card flush">
        {!data ? (
          <p className="empty muted">Loading…</p>
        ) : data.rows.length === 0 ? (
          <p className="empty muted">No lines {from || to ? "in those days" : "posted to it yet"}.</p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>When (UTC)</th>
                  <th>Entry</th>
                  <th>What</th>
                  <th>Against</th>
                  <th className="num">Debit</th>
                  <th className="num">Credit</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((l) => (
                  <tr key={l.line_id}>
                    <td className="nowrap">{l.at}</td>
                    <td className="muted">#{l.entry_id}</td>
                    <td>
                      {l.kind}
                      {l.memo && <span className="muted"> · {l.memo}</span>}
                      {l.instruction_id != null && <span className="muted"> · instruction #{l.instruction_id}</span>}
                    </td>
                    <td>
                      {l.others.map((o, i) => (
                        <span key={o.account}>
                          {i > 0 && ", "}
                          {o.is_gl ? <Link to={`${PAGE}${qs({ account: o.account })}`}>{o.label}</Link> : <code>{o.label}</code>}
                        </span>
                      ))}
                    </td>
                    <td className="num nowrap">{l.debit && `${l.debit} ${l.currency}`}</td>
                    <td className="num nowrap">{l.credit && `${l.credit} ${l.currency}`}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
      {data?.next_before && (
        <p>
          <Link to={`${PAGE}${qs({ account, from, to, before: data.next_before })}`}>Older lines &rarr;</Link>
        </p>
      )}
    </>
  );
}

function Customers({ kind, asOf }: { kind: string; asOf: string }) {
  const { data, error } = useQuery({
    queryKey: ["ledger-customers", kind, asOf],
    queryFn: () => api.get<CustomersView>(`${BASE}/api/ledger/customers${qs({ kind, as_of: asOf })}`),
  });
  if (error) {
    return (
      <>
        <Back asOf={asOf} />
        <ErrorCard error={error} back={{ href: PAGE, label: "the trial balance" }} />
      </>
    );
  }
  return (
    <>
      <Back asOf={asOf} />
      <h1>{data?.label ?? "Customers"}</h1>
      <p className="muted">
        Each account's balance {asOf ? `at the end of ${asOf}` : "now"}, largest first. Its statement
        has every line.
      </p>
      <section className="card flush">
        {!data ? (
          <p className="empty muted">Loading…</p>
        ) : data.rows.length === 0 ? (
          <p className="empty muted">None yet.</p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Account</th>
                  <th>Name</th>
                  <th>Owner</th>
                  <th>Status</th>
                  <th className="num">Debit</th>
                  <th className="num">Credit</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((r) => (
                  <tr key={r.account_ref}>
                    <td>
                      <a href={`/accounts/accounts/${encodeURIComponent(r.id)}`}>
                        <code>{r.account_ref}</code>
                      </a>
                    </td>
                    <td>{r.name}</td>
                    <td>{r.owner}</td>
                    <td className="muted">{r.status}</td>
                    <td className="num nowrap">{r.debit}</td>
                    <td className="num nowrap">{r.credit}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}
