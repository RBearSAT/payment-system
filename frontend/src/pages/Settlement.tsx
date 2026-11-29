// Settlement (/money/settlement), for admins: each rail's pending count with Write file,
// what's awaiting the bank (Complete / Fail), the nostro check and the batches, from
// /money/settlement/api/overview; and one batch (/money/settlement/batches/:id) with its
// entries. The same pages as services/settlement-app/templates/settlement.html and
// batch.html. File contents and account numbers never reach the page.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { FileWritten } from "../api/generated/FileWritten";
import type { FinishOptions } from "../api/generated/FinishOptions";
import type { Nostro } from "../api/generated/Nostro";
import type { SettlementBatch } from "../api/generated/SettlementBatch";
import type { SettlementBatchRow } from "../api/generated/SettlementBatchRow";
import type { SettlementOverview } from "../api/generated/SettlementOverview";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money/settlement";
const API = `${BASE}/api`;

type Notice = { text: string; isError: boolean };
type Say = (n: Notice | null) => void;

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

function NoticeLine({ notice }: { notice: Notice | null }) {
  return (
    notice && (
      <p className={`notice${notice.isError ? " error" : ""}`} role="status">
        {notice.text}
      </p>
    )
  );
}

/** Complete / Fail for one instruction awaiting the bank. */
function ResultButtons({ id, say }: { id: string; say: Say }) {
  const queries = useQueryClient();
  const record = useMutation({
    mutationFn: (status: string) => api.post<Done>(`${API}/results/${id}`, { status }),
    onSuccess: (done) => say({ text: done.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
  });
  const go = (status: string) => {
    say(null);
    record.mutate(status);
  };
  return (
    <div className="inline-form">
      <button className="small" title="The bank confirmed it" disabled={record.isPending} onClick={() => go("completed")}>
        Complete
      </button>
      <button
        className="small secondary"
        title="The bank rejected it"
        disabled={record.isPending}
        onClick={() => go("failed")}
      >
        Fail
      </button>
    </div>
  );
}

/** Another outbox's batch, finished by hand by an admin: released, or marked written. */
function FinishByHand({ id, finish, say }: { id: string; finish: FinishOptions; say: Say }) {
  const queries = useQueryClient();
  const [reason, setReason] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const done = useMutation({
    mutationFn: (action: string) => api.post<Done>(`${API}/batches/${id}/finish`, { action, reason, confirmed }),
    onSuccess: (d) => say({ text: d.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
  });
  const ready = reason.trim() !== "" && (!finish.needs_confirm || confirmed) && !done.isPending;
  const go = (action: string) => {
    say(null);
    done.mutate(action);
  };
  return (
    <section className="card">
      <h2>Finish by hand</h2>
      <p>{finish.note}</p>
      {(finish.can_release || finish.can_write) && (
        <div className="form">
          <label>
            Why
            <input value={reason} maxLength={300} onChange={(e) => setReason(e.target.value)} />
          </label>
          {finish.needs_confirm && (
            <label className="check">
              <input type="checkbox" checked={confirmed} onChange={(e) => setConfirmed(e.target.checked)} /> I checked
              whether its file was sent to the bank
            </label>
          )}
          <div className="inline-form">
            {finish.can_release && (
              <button className="secondary" disabled={!ready} onClick={() => go("release")}>
                Release
              </button>
            )}
            {finish.can_write && (
              <button disabled={!ready} onClick={() => go("written")}>
                Mark written
              </button>
            )}
          </div>
        </div>
      )}
    </section>
  );
}

export function Settlement() {
  const { data, error } = useQuery({
    queryKey: ["settlement", "overview"],
    queryFn: () => api.get<SettlementOverview>(`${API}/overview`),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  const queries = useQueryClient();
  const write = useMutation({
    mutationFn: (rail: string) => api.post<FileWritten>(`${API}/files`, { rail }),
    onSuccess: (w) => setNotice({ text: w.message, isError: w.is_error }),
    onError: (e) => setNotice({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
  });
  return (
    <Layout base={BASE} title="Settlement">
      {(app) => (
        <>
          <h1>Settlement</h1>
          <p className="muted">{app.description}</p>
          {error ? (
            <ErrorCard error={error} back={{ href: "/money", label: "Money" }} />
          ) : !data ? (
            <p className="muted">Loading…</p>
          ) : (
            <>
              {data.key_mismatch && (
                <p className="notice error" role="alert">
                  {data.key_mismatch}
                </p>
              )}
              {data.rotation && <p className="notice">{data.rotation}</p>}
              <NoticeLine notice={notice} />
              <div className="rail-grid">
                {data.rails.map((r) => (
                  <section key={r.rail} className="card rail-card">
                    <h2>{r.label}</h2>
                    <p className="muted">{r.format}</p>
                    <p className="rail-count">
                      <strong>{r.pending}</strong> <span className="muted">pending</span>
                    </p>
                    <button
                      disabled={r.pending === 0 || data.key_mismatch != null || write.isPending}
                      onClick={() => {
                        setNotice(null);
                        write.mutate(r.rail);
                      }}
                    >
                      {write.isPending && write.variables === r.rail ? "Writing…" : `Write ${r.label} file`}
                    </button>
                  </section>
                ))}
              </div>
              <p className="muted form-note">
                Writing a file re-checks each instruction's accounts, decrypts their numbers in memory only, and puts the
                file in the outbox (<code>{data.outbox}</code>). The instructions become <em>submitted</em>; record the
                bank's answer below with Complete / Fail. A check file lists checks to print and mail to billers'
                addresses: record each one Complete once it's cashed. File contents are never shown here.
              </p>
              <Awaiting data={data} say={setNotice} />
              {data.nostro_error && (
                <>
                  <h2 className="hub-section">Nostro accounts</h2>
                  <p className="notice error" role="status">
                    Couldn't check the nostro accounts: {data.nostro_error}
                  </p>
                </>
              )}
              {data.nostro && <NostroCheck n={data.nostro} />}
              <Batches batches={data.batches} />
            </>
          )}
        </>
      )}
    </Layout>
  );
}

function Awaiting({ data, say }: { data: SettlementOverview; say: Say }) {
  return (
    <>
      <h2 className="hub-section">Awaiting the bank</h2>
      <section className="card flush">
        {data.awaiting.length === 0 ? (
          <p className="empty muted">Nothing is waiting for a bank result.</p>
        ) : (
          <>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>#</th>
                    <th>Kind</th>
                    <th>Reference</th>
                    <th>Rail</th>
                    <th className="num">Amount</th>
                    <th>Batch</th>
                    <th>
                      <span className="sr-only">Bank result</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {data.awaiting.map((a) => (
                    <tr key={a.id}>
                      <td className="muted">{a.id}</td>
                      <td>{a.kind}</td>
                      <td>{a.reference}</td>
                      <td className="nowrap">{a.rail}</td>
                      <td className="num nowrap">
                        <strong>{a.amount}</strong> {a.currency}
                      </td>
                      <td>
                        <Link to={`${BASE}/batches/${a.batch_id}`}>#{a.batch_id}</Link>
                      </td>
                      <td className="row-actions">
                        {a.from_correspondent ? (
                          <span className="muted" title="The correspondent bank answers; this app records it by itself">
                            Reported by the correspondent
                          </span>
                        ) : a.file_written ? (
                          <ResultButtons id={a.id} say={say} />
                        ) : (
                          <span className="muted">File not written yet</span>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {data.awaiting.length >= 200 && <p className="muted table-note">Showing the latest 200.</p>}
          </>
        )}
      </section>
    </>
  );
}

function NostroCheck({ n }: { n: Nostro }) {
  return (
    <>
      <h2 className="hub-section">Nostro accounts</h2>
      <p className={`notice${n.differences > 0 ? " error" : ""}`} role="status">
        {n.differences === 0
          ? "The Bank's accounts at the correspondent match the ledger, payment for payment."
          : `${n.differences} difference${n.differences !== 1 ? "s" : ""} between the correspondent's statement and the ledger. Payments abroad keep going: look into each one below.`}
        {n.truncated && " (The ledger had more lines than it sends: the check is incomplete.)"}
      </p>
      <section className="card flush">
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Currency</th>
                <th className="num">Balance there</th>
                <th>Statement since</th>
                <th className="num">Moved (statement)</th>
                <th className="num">Moved (ledger)</th>
                <th>Check</th>
              </tr>
            </thead>
            <tbody>
              {n.rows.map((r) => (
                <tr key={r.currency}>
                  <td>
                    <strong>{r.currency}</strong>
                  </td>
                  <td className="num nowrap">{r.balance}</td>
                  <td className="nowrap muted">{r.since}</td>
                  <td className="num nowrap">{r.correspondent_moved}</td>
                  <td className="num nowrap">{r.ledger_moved}</td>
                  <td>
                    {r.differences.length === 0 ? (
                      <span className="status status-completed">matches</span>
                    ) : (
                      <span className="status status-failed">{r.differences.length + r.more} off</span>
                    )}
                    {r.waiting > 0 && <span className="muted"> · {r.waiting} paid, result not recorded yet</span>}
                    {r.differences.map((d, i) => (
                      <span key={i}>
                        <br />
                        <span className="muted">{d}</span>
                      </span>
                    ))}
                    {r.more > 0 && (
                      <>
                        <br />
                        <span className="muted">and {r.more} more</span>
                      </>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p className="muted table-note">
          Exchange gain or loss on payments abroad so far (quoted, less what the currency cost at the correspondent's
          rate): <strong>{n.fx_gain_loss} USD</strong>.
        </p>
      </section>
    </>
  );
}

function Batches({ batches }: { batches: SettlementBatchRow[] }) {
  return (
    <>
      <h2 className="hub-section">Batches</h2>
      <section className="card flush">
        {batches.length === 0 ? (
          <p className="empty muted">No files written yet.</p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>#</th>
                  <th>Created (UTC)</th>
                  <th>Rail</th>
                  <th className="num">Instructions</th>
                  <th>Total</th>
                  <th>File</th>
                  <th>Status</th>
                </tr>
              </thead>
              <tbody>
                {batches.map((b) => (
                  <tr key={b.id}>
                    <td>
                      <Link to={`${BASE}/batches/${b.id}`}>#{b.id}</Link>
                    </td>
                    <td className="nowrap">{b.created}</td>
                    <td>{b.rail}</td>
                    <td className="num">{b.count}</td>
                    <td className="nowrap">{b.totals}</td>
                    <td>
                      {b.file_name ? (
                        <>
                          <code>{b.file_name}</code>
                          <br />
                          <span className="muted" title={`SHA-256 ${b.sha}`}>
                            SHA-256 {b.sha_short}…
                          </span>
                        </>
                      ) : (
                        b.error && <span className="error">{b.error}</span>
                      )}
                    </td>
                    <td>
                      <span className={`status batch-${b.status}`}>{b.status}</span>
                    </td>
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

export function Batch() {
  const { id = "" } = useParams();
  const { data, error } = useQuery({
    queryKey: ["settlement", "batch", id],
    queryFn: () => api.get<SettlementBatch>(`${API}/batches/${encodeURIComponent(id)}`),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  return (
    <Layout base={BASE} title={`Batch #${id}`}>
      <p className="muted">
        <Link to={BASE}>← Settlement</Link>
      </p>
      {error ? (
        <ErrorCard error={error} back={{ href: BASE, label: "Settlement" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <BatchDetail data={data} notice={notice} say={setNotice} />
      )}
    </Layout>
  );
}

function BatchDetail({ data, notice, say }: { data: SettlementBatch; notice: Notice | null; say: Say }) {
  const b = data.batch;
  return (
    <>
      <h1>
        Batch #{b.id} <span className={`status batch-${b.status}`}>{b.status}</span>
      </h1>
      <NoticeLine notice={notice} />
      <section className="card">
        <dl className="quote">
          <dt>Rail</dt>
          <dd>{b.rail}</dd>
          <dt>Created (UTC)</dt>
          <dd>{b.created}</dd>
          <dt>Instructions</dt>
          <dd>{b.count}</dd>
          <dt>Total</dt>
          <dd>{b.totals}</dd>
          {b.file_name && (
            <>
              <dt>File</dt>
              <dd>
                <code>{b.file_name}</code>
              </dd>
              <dt>SHA-256</dt>
              <dd>
                <code className="wrap">{b.sha}</code>
              </dd>
            </>
          )}
          {data.correspondent_file_id && (
            <>
              <dt>At the correspondent</dt>
              <dd>
                <code>{data.correspondent_file_id}</code>
              </dd>
            </>
          )}
          {b.error && (
            <>
              <dt>Why it wasn't written</dt>
              <dd className="error">{b.error}</dd>
            </>
          )}
        </dl>
        <p className="muted">
          The entries below are what the file holds, from the Bank's records: accounts are shown masked, as everywhere
          else, and the file itself is never opened here.
        </p>
      </section>
      {data.finish && <FinishByHand id={b.id} finish={data.finish} say={say} />}
      <h2 className="hub-section">Entries</h2>
      <section className="card flush">
        {data.entries.length === 0 ? (
          <p className="empty muted">
            {b.error ? "None: the batch was released, and its instructions went back to pending." : "No entries."}
          </p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>#</th>
                  <th>Kind</th>
                  <th>Reference</th>
                  <th>From</th>
                  <th>To</th>
                  <th className="num">Amount</th>
                  <th>Status</th>
                  <th>
                    <span className="sr-only">Bank result</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {data.entries.map((e) => (
                  <tr key={e.id}>
                    <td className="muted">{e.id}</td>
                    <td>{e.kind}</td>
                    <td>{e.reference}</td>
                    <td>{e.from}</td>
                    <td>{e.to}</td>
                    <td className="num nowrap">
                      <strong>{e.amount}</strong> {e.currency}
                      {e.fx_note && (
                        <>
                          <br />
                          <span className="muted">{e.fx_note}</span>
                        </>
                      )}
                    </td>
                    <td>
                      <span className={`status status-${e.status}`}>{e.status}</span>
                      {e.failure_reason && (
                        <>
                          <br />
                          <span className="muted">{e.failure_reason}</span>
                        </>
                      )}
                    </td>
                    <td className="row-actions">
                      {e.awaiting &&
                        (data.can_record ? (
                          <ResultButtons id={e.id} say={say} />
                        ) : data.abroad ? (
                          <span className="muted">Reported by the correspondent</span>
                        ) : (
                          <span className="muted">File not written yet</span>
                        ))}
                    </td>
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
