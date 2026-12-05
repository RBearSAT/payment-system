// An account's statement (/accounts/accounts/:id): its balance and latest lines, from
// /accounts/api/accounts/:id. The same page as services/account-app/templates/statement.html.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useParams } from "react-router";
import { api } from "../api/client";
import type { AppHeader } from "../api/generated/AppHeader";
import type { MonthList } from "../api/generated/MonthList";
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
      {(app) => <Body app={app} id={id} statement={{ data, error }} />}
    </Layout>
  );
}

function Body({
  app,
  id,
  statement,
}: {
  app: AppHeader;
  id: string;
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

      {a.status === "dormant" && <Dormant base={app.base} id={id} />}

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

      <MonthlyStatements base={app.base} id={id} />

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

/** Its monthly statements, newest first: each as a page and as a PDF. */
function MonthlyStatements({ base, id }: { base: string; id: string }) {
  const url = `${base}/api/accounts/${encodeURIComponent(id)}/statements`;
  const { data, error } = useQuery({ queryKey: ["statement-months", id], queryFn: () => api.get<MonthList>(url) });
  if (error || !data?.months?.length) return null;
  return (
    <section className="card" aria-label="Monthly statements">
      <h2>Monthly statements</h2>
      <ul className="monthly-list">
        {data.months.map((m) => (
          <li key={m.month}>
            <a href={`${base}/accounts/${encodeURIComponent(id)}/statements/${m.month}`}>{m.label}</a>
            {!m.is_final && <span className="muted"> (to date)</span>}{" "}
            <a className="muted" href={`${url}/${m.month}/pdf`} aria-label={`${m.label} as a PDF`}>
              PDF
            </a>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** A dormant deposit: what that means, and the way to wake it (its owner, or an admin). */
function Dormant({ base, id }: { base: string; id: string }) {
  const queries = useQueryClient();
  const wake = useMutation({
    mutationFn: () => api.post<{ message: string }>(`${base}/api/accounts/${encodeURIComponent(id)}/reactivate`, {}),
    onSuccess: () => queries.invalidateQueries(),
  });
  return (
    <section className="card notice-card" aria-label="Dormant">
      <p>
        <strong>This account is dormant:</strong> nobody has used it for 12 months. It still receives money
        and earns interest, but pays nothing out until it's reactivated.
      </p>
      {wake.error ? <p className="error">{wake.error.message}</p> : null}
      <button type="button" disabled={wake.isPending} onClick={() => wake.mutate()}>
        Reactivate it
      </button>
    </section>
  );
}
