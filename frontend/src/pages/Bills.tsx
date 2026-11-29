// My bills (/money/bill-payments/bills): the bills, the status tabs, the add-bill form
// (search the directory, choose a biller, then the account number with it) and an
// admin's actions, from /money/bill-payments/api. The same page as
// services/bill-payment-app/templates/bills.html (that app is now part of instruction-app).
//
// The customer number is sent once and never shown again: after a refused add it's
// cleared, as the askama page does, and the list only has masked numbers.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { BillRow } from "../api/generated/BillRow";
import type { BillerHit } from "../api/generated/BillerHit";
import type { Bills as Data } from "../api/generated/Bills";
import type { Done } from "../api/generated/Done";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money/bill-payments";
const API = `${BASE}/api`;
const STATUSES = [
  { label: "All", status: "" },
  { label: "Active", status: "active" },
  { label: "Frozen", status: "frozen" },
  { label: "Closed", status: "closed" },
];

type Notice = { text: string; isError: boolean };

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

export function Bills() {
  const [params, setParams] = useSearchParams();
  const status = params.get("status") ?? "";
  const list = useQuery({
    queryKey: ["bills", status],
    queryFn: () => api.get<Data>(status ? `${API}/bills?status=${encodeURIComponent(status)}` : `${API}/bills`),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  const { data, error } = list;
  return (
    <Layout base={BASE} title="My bills">
      <h1>{data?.admin ? "Bills" : "My bills"}</h1>
      <p className="muted">
        {data?.admin ? "Everyone's" : "Your"} accounts with billers, paid from your accounts at this Bank on{" "}
        <a href={BASE}>Pay a bill</a>. A biller with bank details is paid electronically (ACH); one with only a mailing
        address, by check.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      {error ? (
        <ErrorCard error={error} back={{ href: BASE, label: "Bill Payment" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <AddBill
            admin={data.admin}
            params={params}
            choose={(id) =>
              setParams((p) => {
                const next = new URLSearchParams(p);
                next.delete("q");
                if (id) next.set("biller", id);
                else next.delete("biller");
                return next;
              })
            }
            search={(q) =>
              setParams((p) => {
                const next = new URLSearchParams(p);
                next.delete("biller");
                next.set("q", q);
                return next;
              })
            }
            onDone={setNotice}
          />
          <nav className="tabs" aria-label="Filter by status">
            {STATUSES.map((t) => (
              <Link
                key={t.label}
                to={t.status ? `?status=${t.status}` : "."}
                className={t.status === status ? "active" : undefined}
                aria-current={t.status === status ? "page" : undefined}
                onClick={() => setNotice(null)}
              >
                {t.label}
              </Link>
            ))}
          </nav>
          <Rows data={data} onDone={setNotice} />
        </>
      )}
    </Layout>
  );
}

/** The add-bill form: where it is (a search, or a biller chosen) is in the address, as
 * on the askama page, so the browser's back button works. */
function AddBill({
  admin,
  params,
  choose,
  search,
  onDone,
}: {
  admin: boolean;
  params: URLSearchParams;
  choose: (id: string | null) => void;
  search: (q: string) => void;
  onDone: (n: Notice | null) => void;
}) {
  const q = params.get("q")?.trim() ?? "";
  const billerId = params.get("biller");
  const [open, setOpen] = useState(params.has("add") || q !== "" || billerId != null);
  const [typed, setTyped] = useState(q);
  const found = useQuery({
    queryKey: ["billers", q],
    queryFn: () => api.get<BillerHit[]>(`${API}/billers?q=${encodeURIComponent(q)}`),
    enabled: q !== "" && billerId == null,
  });
  const chosen = useQuery({
    queryKey: ["biller", billerId],
    queryFn: () => api.get<BillerHit>(`${API}/billers/${encodeURIComponent(billerId!)}`),
    enabled: billerId != null,
  });
  return (
    <details className="card new-form" id="open" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>+ Add bill</summary>
      {billerId != null ? (
        chosen.error ? (
          <p className="form-error">
            {chosen.error instanceof ApiFailure && chosen.error.status === 404
              ? `Biller ${billerId} isn't in the directory.`
              : said(chosen.error)}{" "}
            <a href={`${BASE}/bills#open`} onClick={(e) => (e.preventDefault(), choose(null))}>
              Search again
            </a>
          </p>
        ) : chosen.data ? (
          <BillForm biller={chosen.data} admin={admin} again={() => choose(null)} onDone={onDone} />
        ) : (
          <p className="muted">Loading…</p>
        )
      ) : (
        <>
          <form
            className="form-grid accounts-form"
            role="search"
            onSubmit={(e) => {
              e.preventDefault();
              search(typed.trim());
            }}
          >
            <label className="wide">
              Biller <span className="hint">type at least 2 characters of its name</span>
              <input
                value={typed}
                onChange={(e) => setTyped(e.target.value)}
                maxLength={60}
                placeholder="e.g. Power"
                required
                minLength={2}
              />
            </label>
            <div className="wide">
              <button type="submit">Search</button>
            </div>
          </form>
          {q !== "" &&
            (found.error ? (
              <p className="form-error">{said(found.error)}</p>
            ) : !found.data ? (
              <p className="muted">Searching…</p>
            ) : (
              <>
                {found.data.length === 0 ? (
                  <p className="muted">No biller's name contains "{q}".</p>
                ) : (
                  <div className="table-wrap">
                    <table className="biller-results">
                      <thead>
                        <tr>
                          <th>Biller</th>
                          <th>Kind</th>
                          <th>City</th>
                          <th>Paid</th>
                          <th>
                            <span className="sr-only">Choose</span>
                          </th>
                        </tr>
                      </thead>
                      <tbody>
                        {found.data.map((b) => (
                          <tr key={b.id}>
                            <td>{b.name}</td>
                            <td>{b.category}</td>
                            <td>{b.city}</td>
                            <td>{b.paid_by}</td>
                            <td className="row-actions">
                              <a
                                className="button small"
                                href={`${BASE}/bills?biller=${b.id}#open`}
                                onClick={(e) => (e.preventDefault(), choose(b.id))}
                              >
                                Choose
                              </a>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
                <p className="muted">
                  Not listed? <a href={`${BASE}/billers#add`}>Add it to the directory</a> with its mailing address: it's
                  paid by check until an admin adds its bank details.
                </p>
              </>
            ))}
        </>
      )}
    </details>
  );
}

function BillForm({
  biller,
  admin,
  again,
  onDone,
}: {
  biller: BillerHit;
  admin: boolean;
  again: () => void;
  onDone: (n: Notice | null) => void;
}) {
  const queries = useQueryClient();
  const [number, setNumber] = useState("");
  const [nickname, setNickname] = useState("");
  const [owner, setOwner] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const add = useMutation({
    mutationFn: () =>
      api.post<Done>(`${API}/bills`, { biller_id: Number(biller.id), customer_number: number, nickname, owner }),
    onSuccess: (done) => {
      onDone({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["bills"] });
      again();
    },
    // For safety the number isn't kept: it's typed again.
    onError: (e) => {
      setProblem(said(e));
      setNumber("");
    },
  });
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onDone(null);
    add.mutate();
  };
  return (
    <>
      {problem && <p className="form-error">{problem}</p>}
      <p>
        <strong>{biller.name}</strong>{" "}
        <span className="muted">
          · {biller.category} · {biller.address} · paid {biller.paid_by}
        </span>{" "}
        ·{" "}
        <a href={`${BASE}/bills#open`} onClick={(e) => (e.preventDefault(), again())}>
          choose another
        </a>
      </p>
      <form onSubmit={submit} className="form-grid accounts-form" autoComplete="off">
        <label>
          Your account number <span className="hint">with {biller.name} (for a card, the card number)</span>
          <input
            value={number}
            onChange={(e) => setNumber(e.target.value)}
            maxLength={30}
            placeholder="e.g. 55012345"
            required
            autoComplete="off"
            className="upper"
          />
        </label>
        <label>
          Nickname <span className="hint">optional: {biller.name} if blank</span>
          <input
            value={nickname}
            onChange={(e) => setNickname(e.target.value)}
            maxLength={100}
            placeholder="e.g. Electric"
          />
        </label>
        <p className="wide muted sensitive-note">
          Your account number is encrypted as soon as it reaches the Broker and from then on only shown as Xs and its
          last 4 characters. It goes with each payment (in the ACH entry, or on the check's memo line) so the biller
          knows whose bill is paid.{problem && " For your safety it isn't filled in again: please re-type it."}
        </p>
        {admin && (
          <label>
            Owner <span className="hint">blank: yours</span>
            <input
              value={owner}
              onChange={(e) => setOwner(e.target.value)}
              maxLength={64}
              placeholder="an Identity user name"
              autoCapitalize="off"
              spellCheck={false}
            />
          </label>
        )}
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Adding…" : "Add bill"}
          </button>
        </div>
      </form>
    </>
  );
}

function Rows({ data, onDone }: { data: Data; onDone: (n: Notice | null) => void }) {
  if (data.rows.length === 0) {
    return (
      <section className="card flush">
        <p className="empty muted">
          {data.filter ? `No ${data.filter} bills.` : 'No bills yet. Use "+ Add bill" above to add one.'}
        </p>
      </section>
    );
  }
  return (
    <section className="card flush">
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th>Reference</th>
              <th>Nickname</th>
              <th>Biller</th>
              <th>Your number</th>
              <th>Opened</th>
              {data.admin && <th>Owner</th>}
              <th>Status</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {data.rows.map((b) => (
              <Bill key={b.id} b={b} admin={data.admin} onDone={onDone} />
            ))}
          </tbody>
        </table>
      </div>
      {data.rows.length >= data.limit && <p className="muted table-note">Showing the latest {data.limit}.</p>}
    </section>
  );
}

function Bill({ b, admin, onDone }: { b: BillRow; admin: boolean; onDone: (n: Notice | null) => void }) {
  const queries = useQueryClient();
  const [owner, setOwner] = useState("");
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/bills/${b.id}/${w.path}`, w.body),
    onSuccess: (done) => {
      onDone({ text: done.message, isError: false });
      setOwner("");
    },
    onError: (e) => onDone({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["bills"] }),
  });
  const status = (next: string) => write.mutate({ path: "status", body: { status: next } });
  return (
    <>
      {b.head && (
        <tr className="owner-group">
          <th colSpan={admin ? 8 : 7} scope="rowgroup">
            {b.head.owner}{" "}
            <span className="muted">
              · {b.head.count}
              {b.head.totals && ` · ${b.head.totals}`}
            </span>
          </th>
        </tr>
      )}
      <tr>
        <td>
          <code>{b.account_ref}</code>
        </td>
        <td>{b.nickname}</td>
        <td>{b.biller}</td>
        <td>
          <span className="masked">{b.number}</span>
        </td>
        <td className="nowrap">{b.opened}</td>
        {admin && <td>{b.owner}</td>}
        <td>
          <span className={`status status-${b.status}`}>{b.status}</span>
        </td>
        <td className="row-actions">
          {(b.can_freeze || b.can_unfreeze || b.can_close) && (
            <div>
              {b.can_freeze && (
                <button className="small secondary" disabled={write.isPending} onClick={() => status("frozen")}>
                  Freeze
                </button>
              )}
              {b.can_unfreeze && (
                <button className="small" disabled={write.isPending} onClick={() => status("active")}>
                  Unfreeze
                </button>
              )}
              {b.can_close && (
                // Closing is permanent, so it takes a second click.
                <details className="confirm">
                  <summary className="small danger">Close…</summary>
                  <div className="confirm-box">
                    <span>
                      Close <code>{b.account_ref}</code> for good?
                    </span>
                    <button className="small danger-solid" disabled={write.isPending} onClick={() => status("closed")}>
                      Yes, close
                    </button>
                  </div>
                </details>
              )}
            </div>
          )}
          {admin && b.status !== "closed" && (
            <details className="confirm">
              <summary className="small secondary">Give to…</summary>
              <form
                className="confirm-box"
                onSubmit={(e) => {
                  e.preventDefault();
                  write.mutate({ path: "owner", body: { owner } });
                }}
              >
                <label>
                  New owner{" "}
                  <input
                    value={owner}
                    onChange={(e) => setOwner(e.target.value)}
                    maxLength={64}
                    required
                    autoCapitalize="off"
                    spellCheck={false}
                    placeholder="user name"
                  />
                </label>
                <button className="small" disabled={write.isPending}>
                  Give
                </button>
              </form>
            </details>
          )}
        </td>
      </tr>
    </>
  );
}
