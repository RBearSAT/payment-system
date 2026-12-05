// An account's statement (/accounts/accounts/:id): its balance and latest lines, from
// /accounts/api/accounts/:id. The same page as services/account-app/templates/statement.html.
import { useQuery } from "@tanstack/react-query";
import { useParams } from "react-router";
import { api } from "../api/client";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Statement as Data } from "../api/generated/Statement";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts";

export function Statement() {
  const { id = "" } = useParams();
  // Both read here: TanStack re-renders for the fields read, and Body may first run
  // after the answer is in.
  const { data, error } = useQuery({
    queryKey: ["statement", id],
    queryFn: () => api.get<Data>(`${BASE}/api/accounts/${encodeURIComponent(id)}`),
  });
  return (
    <Layout base={BASE} title={data?.account.account_ref}>
      {(app) => <Body app={app} statement={{ data, error }} />}
    </Layout>
  );
}

function Body({
  app,
  statement,
}: {
  app: AppHeader;
  statement: { data?: Data; error: Error | null };
}) {
  const back = (
    <p>
      <a href={`${app.base}/`}>&larr; Accounts</a>
    </p>
  );
  if (statement.error) {
    return (
      <>
        {back}
        <ErrorCard error={statement.error} back={{ href: `${app.base}/`, label: "Accounts" }} />
      </>
    );
  }
  const s = statement.data;
  if (!s) return <p className="muted">Loading…</p>;
  const a = s.account;
  return (
    <>
      {back}
      <h1>
        <code>{a.account_ref}</code> · {a.name}
      </h1>
      <p className="muted">
        {a.kind} · <span className="masked">{a.number}</span> · {a.status.replace("_", " ")}
      </p>
      {a.product && (
        <p className="muted">
          On <strong>{a.product}</strong>: {a.terms}
        </p>
      )}

      <section className="card">
        <p>
          <strong>{a.balance_label}:</strong> {a.balance} {a.currency}
          {a.available !== "" && (
            <span className="muted"> · available {a.available} (payments out on their way are held)</span>
          )}
          {a.limit !== "" && <span className="muted"> · limit {a.limit}</span>}
        </p>
        {a.interest !== "" && <p className="muted">Interest: {a.interest}.</p>}
      </section>

      <section className="card flush">
        {s.lines.length === 0 ? (
          <p className="empty muted">Nothing posted to it yet.</p>
        ) : (
          <>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>When</th>
                    <th>What</th>
                    <th className="num">Amount</th>
                    <th className="num">{a.balance_label} after</th>
                  </tr>
                </thead>
                <tbody>
                  {s.lines.map((l, i) => (
                    <tr key={i}>
                      <td className="nowrap">{l.at}</td>
                      <td>
                        {l.what}
                        {l.instruction_id != null && <span className="muted"> #{l.instruction_id}</span>}
                      </td>
                      <td className="num nowrap">
                        {l.is_credit && "+"}
                        {l.amount}
                      </td>
                      <td className="num nowrap">{l.balance}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {s.lines.length >= s.limit && <p className="muted table-note">Showing the latest {s.limit}.</p>}
          </>
        )}
      </section>
    </>
  );
}
