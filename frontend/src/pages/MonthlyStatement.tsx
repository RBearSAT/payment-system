// One month's statement (/accounts/accounts/:id/statements/:month), from
// /accounts/api/accounts/:id/statements/:month: Mock National Bank's letterhead, the
// totals, the notes and every line, with the same month as a PDF to download. The page
// shows the web logo; printed, the print one (as the PDF does).
import { useQuery } from "@tanstack/react-query";
import { useParams } from "react-router";
import { api } from "../api/client";
import type { MonthList } from "../api/generated/MonthList";
import type { MonthView } from "../api/generated/MonthView";
import { ErrorCard, Layout } from "../Layout";
import { Logo } from "../Logo";

const BASE = "/accounts";

export function MonthlyStatement() {
  const { id = "", month = "" } = useParams();
  const api_ = `${BASE}/api/accounts/${encodeURIComponent(id)}/statements`;
  const { data, error } = useQuery({
    queryKey: ["monthly-statement", id, month],
    queryFn: () => api.get<MonthView>(`${api_}/${encodeURIComponent(month)}`),
  });
  const months = useQuery({ queryKey: ["statement-months", id], queryFn: () => api.get<MonthList>(api_) });
  const back = `${BASE}/accounts/${encodeURIComponent(id)}`;
  return (
    <Layout base={BASE} title={data ? `${data.account_ref} ${data.label}` : "Statement"}>
      <p className="no-print">
        <a href={back}>&larr; Account</a>
      </p>
      {error ? (
        <ErrorCard error={error} back={{ href: back, label: "the account" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <div className="statement-actions no-print">
            <MonthPicker id={id} month={month} list={months.data} />
            <a className="button" href={`${api_}/${encodeURIComponent(data.month)}/pdf`} download={data.pdf_name}>
              Download PDF
            </a>
            <button type="button" className="secondary" onClick={() => window.print()}>
              Print
            </button>
          </div>
          <Sheet s={data} />
        </>
      )}
    </Layout>
  );
}

function MonthPicker({ id, month, list }: { id: string; month: string; list?: MonthList }) {
  if (!list || list.months.length < 2) return null;
  return (
    <label className="month-picker">
      Month{" "}
      <select
        value={month}
        onChange={(e) => {
          window.location.assign(`${BASE}/accounts/${encodeURIComponent(id)}/statements/${e.target.value}`);
        }}
      >
        {list.months.map((m) => (
          <option key={m.month} value={m.month}>
            {m.label}
            {m.is_final ? "" : " (to date)"}
          </option>
        ))}
      </select>
    </label>
  );
}

function Sheet({ s }: { s: MonthView }) {
  return (
    <article className="statement-sheet" aria-label={`${s.bank} statement, ${s.label}`}>
      <header className="sheet-head">
        <div className="sheet-brand">
          <span className="only-screen">
            <Logo size={64} />
          </span>
          <span className="only-print">
            <Logo variant="print" size={64} />
          </span>
          <div className="wordmark">
            <i>Mock</i>
            <b>NATIONAL BANK</b>
            <small>{s.motto}</small>
          </div>
        </div>
        <div className="sheet-period">
          <small>Monthly statement</small>
          <h1>{s.label}</h1>
          <div>{s.period}</div>
          <div className={s.is_final ? "final" : "not-final"}>{s.status}</div>
        </div>
      </header>

      <div className="sheet-top">
        <section aria-label="Account">
          <small className="label">Account</small>
          <h2>{s.name}</h2>
          <div>
            {s.kind} · <span className="masked">{s.number}</span> · <code>{s.account_ref}</code>
          </div>
          {s.product && <div className="muted">{s.product}</div>}
          <div className="muted">Amounts in {s.currency}</div>
        </section>
        <section className="sheet-summary" aria-label="Summary">
          <small className="label">Summary</small>
          <table>
            <tbody>
              {s.summary.map((r) => (
                <tr key={r.label} className={r.total ? "total" : undefined}>
                  <th scope="row">{r.label}</th>
                  <td className="num">{r.amount}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      </div>

      {s.notes.length > 0 && (
        <ul className="sheet-notes">
          {s.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}

      <div className="table-wrap">
        <table className="sheet-lines">
          <thead>
            <tr>
              <th>Date</th>
              <th>Description</th>
              <th className="num">Amount</th>
              <th className="num">{s.is_card ? "Owed" : "Balance"}</th>
            </tr>
          </thead>
          <tbody>
            {s.lines.length === 0 ? (
              <tr>
                <td colSpan={4} className="muted">
                  Nothing was posted this month.
                </td>
              </tr>
            ) : (
              s.lines.map((l, i) => (
                <tr key={i}>
                  <td className="nowrap muted">{l.date}</td>
                  <td>
                    {l.what}
                    {l.instruction_id != null && <span className="muted"> #{l.instruction_id}</span>}
                  </td>
                  <td className={`num nowrap${l.is_credit ? " credit" : ""}`}>
                    {l.is_credit && !s.is_card && "+"}
                    {l.amount}
                  </td>
                  <td className="num nowrap">{l.balance}</td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      {s.truncated && <p className="muted">Only the first lines are listed here; the summary counts them all.</p>}
      <footer className="sheet-foot">
        {s.bank} · {s.motto}. Not a real bank: demonstration money only. Generated {s.generated}.
      </footer>
    </article>
  );
}
