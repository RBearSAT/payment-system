// Account Management (/accounts): the Bank's own accounts (deposits and the credit cards
// it issues), the status tabs, an admin's open-account form and actions (freeze,
// close, cash deposit, card charge, give away), from /accounts/api/accounts. The same
// page as services/account-app/templates/accounts.html.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { BankAccounts as Data } from "../api/generated/BankAccounts";
import type { BankRow } from "../api/generated/BankRow";
import type { Done } from "../api/generated/Done";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts";
const API = `${BASE}/api/accounts`;
const STATUSES = [
  { label: "All", status: "" },
  { label: "Active", status: "active" },
  { label: "Frozen", status: "frozen" },
  { label: "Closed", status: "closed" },
];
type Kind = "deposit" | "credit_card";
const KINDS: { kind: Kind; label: string }[] = [
  { kind: "deposit", label: "Deposit account" },
  { kind: "credit_card", label: "Credit card" },
];

type Notice = { text: string; isError: boolean };
type Say = (n: Notice | null) => void;

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

export function Accounts() {
  const [params] = useSearchParams();
  const status = params.get("status") ?? "";
  const asked = params.get("new");
  const { data, error } = useQuery({
    queryKey: ["accounts", status],
    queryFn: () => api.get<Data>(status ? `${API}?status=${encodeURIComponent(status)}` : API),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  return (
    <Layout base={BASE} title="Accounts">
      <h1>Accounts</h1>
      <p className="muted">
        {data?.admin ? "Everyone's" : "Your"} accounts with the Bank: deposit accounts and credit cards it issues.
        {data && !data.admin && " The Bank opens them for you."} Accounts at other banks, which you move money to
        and from, are under <a href="/accounts/external">External accounts</a>; bills are in{" "}
        <a href="/money/bill-payments/bills">Bill Payment</a>.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      {error ? (
        <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          {data.admin && (
            <OpenForm
              data={data}
              initial={KINDS.some((k) => k.kind === asked) ? (asked as Kind) : null}
              say={setNotice}
            />
          )}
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
          <Rows data={data} say={setNotice} />
        </>
      )}
    </Layout>
  );
}

const blank = (kind: Kind) => ({ kind, name: "", account_type: "checking", credit_limit: "", owner: "" });

function OpenForm({ data, initial, say }: { data: Data; initial: Kind | null; say: Say }) {
  const queries = useQueryClient();
  const [open, setOpen] = useState(initial != null);
  const [form, setForm] = useState(blank(initial ?? "deposit"));
  const [problem, setProblem] = useState<string | null>(null);
  const add = useMutation({
    mutationFn: () => api.post<Done>(API, form),
    onSuccess: (done) => {
      setProblem(null);
      setForm(blank(form.kind));
      setOpen(false);
      say({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["accounts"] });
    },
    // Nothing in it is sensitive (the Bank issues the numbers), so it's all kept.
    onError: (e) => setProblem(said(e)),
  });
  const field = (name: keyof ReturnType<typeof blank>) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    add.mutate();
  };
  const card = form.kind === "credit_card";
  return (
    <details className="card new-form" id="open" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>+ Open account</summary>
      <nav className="tabs kind-tabs" aria-label="Kind of account">
        {KINDS.map((k) => (
          <a
            key={k.kind}
            href={`${BASE}?new=${k.kind}#open`}
            className={k.kind === form.kind ? "active" : undefined}
            aria-current={k.kind === form.kind ? "page" : undefined}
            onClick={(e) => {
              e.preventDefault();
              setProblem(null);
              setForm((f) => ({ ...f, kind: k.kind }));
            }}
          >
            {k.label}
          </a>
        ))}
      </nav>
      {problem && <p className="form-error">{problem}</p>}
      <form onSubmit={submit} className="form-grid accounts-form" autoComplete="off">
        <label>
          Holder name
          <input value={form.name} onChange={field("name")} maxLength={100} placeholder="e.g. Jane Doe" required />
        </label>
        {card ? (
          <label>
            Credit limit <span className="hint">{data.currency}</span>
            <input
              value={form.credit_limit}
              onChange={field("credit_limit")}
              inputMode="decimal"
              maxLength={20}
              placeholder="e.g. 5,000.00"
              required
            />
          </label>
        ) : (
          <label>
            Account type
            <select value={form.account_type} onChange={field("account_type")}>
              <option value="checking">Checking</option>
              <option value="savings">Savings</option>
            </select>
          </label>
        )}
        <label>
          Currency <span className="fixed-value">{data.currency}</span>
        </label>
        {data.admin && (
          <label>
            Owner <span className="hint">blank: yours</span>
            <input
              value={form.owner}
              onChange={field("owner")}
              maxLength={64}
              placeholder="an Identity user name"
              autoCapitalize="off"
              spellCheck={false}
            />
          </label>
        )}
        <p className="wide muted sensitive-note">
          The Bank issues the {card ? "card number and expiry" : "account number"} and encrypts it at once: from then on
          it's only shown as Xs and its last 4 digits.
        </p>
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Opening…" : "Open account"}
          </button>
        </div>
      </form>
    </details>
  );
}

function Rows({ data, say }: { data: Data; say: Say }) {
  if (data.rows.length === 0) {
    return (
      <section className="card flush">
        <p className="empty muted">
          {data.filter
            ? `No ${data.filter} accounts.`
            : data.admin
              ? 'No accounts yet. Use "+ Open account" above to open one.'
              : "No accounts yet: the Bank opens them for you."}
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
              <th>Holder</th>
              <th>Kind</th>
              <th>Details</th>
              <th>Number</th>
              <th>Limit</th>
              <th className="num">Balance</th>
              <th>Currency</th>
              <th>Opened</th>
              {data.admin && <th>Owner</th>}
              <th>Status</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {data.rows.map((a) => (
              <AccountRow key={a.id} a={a} admin={data.admin} say={say} />
            ))}
          </tbody>
        </table>
      </div>
      {data.rows.length >= data.limit && <p className="muted table-note">Showing the latest {data.limit}.</p>}
    </section>
  );
}

function AccountRow({ a, admin, say }: { a: BankRow; admin: boolean; say: Say }) {
  const queries = useQueryClient();
  const [owner, setOwner] = useState("");
  const [amount, setAmount] = useState("");
  const [text, setText] = useState("");
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${a.id}/${w.path}`, w.body),
    onSuccess: (done) => {
      say({ text: done.message, isError: false });
      setOwner("");
      setAmount("");
      setText("");
    },
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["accounts"] }),
  });
  const status = (next: string) => write.mutate({ path: "status", body: { status: next } });
  const post = (e: FormEvent) => {
    e.preventDefault();
    write.mutate({ path: a.is_card ? "charge" : "deposit", body: { amount, text } });
  };
  return (
    <>
      {a.head && (
        <tr className="owner-group">
          <th colSpan={admin ? 12 : 11} scope="rowgroup">
            {a.head.owner}{" "}
            <span className="muted">
              · {a.head.count}
              {a.head.totals && ` · ${a.head.totals}`}
            </span>
          </th>
        </tr>
      )}
      <tr>
        <td>
          <Link to={`${BASE}/accounts/${a.id}`}>
            <code>{a.account_ref}</code>
          </Link>
        </td>
        <td>{a.name}</td>
        <td>{a.kind}</td>
        <td className="nowrap">
          {a.detail && (
            <>
              <span className="muted">{a.detail_label}</span> <code>{a.detail}</code>
            </>
          )}
        </td>
        <td>
          <span className="masked">{a.number}</span>
        </td>
        <td className="nowrap">{a.limit}</td>
        <td className="num nowrap">
          {a.is_card && <span className="muted">owed </span>}
          {a.balance}
          {a.available && (
            <>
              <br />
              <span className="muted">available {a.available}</span>
            </>
          )}
        </td>
        <td>{a.currency}</td>
        <td className="nowrap">{a.opened}</td>
        {admin && <td>{a.owner}</td>}
        <td>
          <span className={`status status-${a.status}`}>{a.status}</span>
        </td>
        <td className="row-actions">
          {(a.can_freeze || a.can_unfreeze || a.can_close) && (
            <div>
              {a.can_freeze && (
                <button className="small secondary" disabled={write.isPending} onClick={() => status("frozen")}>
                  Freeze
                </button>
              )}
              {a.can_unfreeze && (
                <button className="small" disabled={write.isPending} onClick={() => status("active")}>
                  Unfreeze
                </button>
              )}
              {a.can_close && (
                // Closing is permanent, so it takes a second click.
                <details className="confirm">
                  <summary className="small danger">Close…</summary>
                  <div className="confirm-box">
                    <span>
                      Close <code>{a.account_ref}</code> for good?
                    </span>
                    <button className="small danger-solid" disabled={write.isPending} onClick={() => status("closed")}>
                      Yes, close
                    </button>
                  </div>
                </details>
              )}
            </div>
          )}
          {admin && a.status === "active" && (
            <details className="confirm">
              <summary className="small secondary">{a.is_card ? "Charge…" : "Deposit…"}</summary>
              <form className="confirm-box" onSubmit={post}>
                <label>
                  {a.is_card ? "Amount" : "Cash"}{" "}
                  <input
                    value={amount}
                    onChange={(e) => setAmount(e.target.value)}
                    inputMode="decimal"
                    maxLength={20}
                    required
                    placeholder={a.is_card ? "e.g. 42.50" : "e.g. 500.00"}
                  />
                </label>
                <label>
                  {a.is_card ? "Merchant" : "Memo"}{" "}
                  <input
                    value={text}
                    onChange={(e) => setText(e.target.value)}
                    maxLength={100}
                    required={a.is_card}
                    placeholder={a.is_card ? "e.g. Corner Grocery" : "optional"}
                  />
                </label>
                <button className="small" disabled={write.isPending}>
                  {a.is_card ? "Post charge" : "Deposit"}
                </button>
              </form>
            </details>
          )}
          {admin && a.status !== "closed" && (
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
