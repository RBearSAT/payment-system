// The Bank's closed days (/accounts/days, admins), from /accounts/api/days: each day the
// Broker closed, the interest every deposit earned that day, and on a month's last day
// what was paid and charged. The Broker closes each day by itself once it's over; the
// button closes any it missed (it was down, say) now.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { Days as Data } from "../api/generated/Days";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts";
const API = `${BASE}/api/days`;

type Notice = { text: string; isError: boolean };

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

export function Days() {
  const { data, error } = useQuery({ queryKey: ["days"], queryFn: () => api.get<Data>(API) });
  const [notice, setNotice] = useState<Notice | null>(null);
  const queries = useQueryClient();
  const close = useMutation({
    mutationFn: () => api.post<Done>(`${API}/close`, {}),
    onSuccess: (done) => {
      setNotice({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["days"] });
    },
    onError: (e) => setNotice({ text: said(e), isError: true }),
  });
  return (
    <Layout base={BASE} title="Days">
      <h1>Closed days</h1>
      <p className="muted">
        Once a day is over (US Eastern), the Bank closes it by itself: every deposit earns that day's interest on
        its balance at the end of it. On a month's last day the month's interest is paid, rounded to the cent, and
        monthly fees are charged unless the balance stayed at or above the waiver all month.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      <p>
        <button type="button" disabled={close.isPending} onClick={() => close.mutate()}>
          Close missed days now
        </button>{" "}
        <span className="muted">Only needed if the Bank was down when a day ended.</span>
      </p>
      {error ? (
        <ErrorCard error={error} back={{ href: BASE, label: "Accounts" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : data.rows.length === 0 ? (
        <section className="card">
          <p className="empty muted">No day has been closed yet.</p>
        </section>
      ) : (
        <section className="card flush">
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Day</th>
                  <th className="num">Deposits</th>
                  <th className="num">Interest earned</th>
                  <th>Month end</th>
                  <th>Closed</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((d) => (
                  <tr key={d.day}>
                    <td className="nowrap">
                      {d.day} <span className="muted">{d.weekday}</span>
                    </td>
                    <td className="num">{d.deposits}</td>
                    <td className="num nowrap">{d.accrued}</td>
                    <td>
                      {d.month_end ? (
                        <>
                          <strong>{d.month_end.month}:</strong> {d.month_end.interest_paid} {data.currency} interest
                          paid to {d.month_end.interest_paid_to}; {d.month_end.fees} {data.currency} in fees from{" "}
                          {d.month_end.fees_charged}, {d.month_end.fees_waived} waived
                        </>
                      ) : (
                        <span className="muted">—</span>
                      )}
                    </td>
                    <td className="nowrap muted">
                      {d.closed_at} by {d.closed_by}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {data.rows.length >= data.limit && <p className="muted table-note">Showing the latest {data.limit}.</p>}
        </section>
      )}
    </Layout>
  );
}
