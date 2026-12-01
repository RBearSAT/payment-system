// External accounts (/accounts/external): the funding accounts at other banks, the status
// tabs, the add-account form and an admin's actions, from /accounts/external/api/accounts.
// The same page as services/external-account-app/templates/funding.html.
//
// The account number or IBAN is sent once and never shown again: after a refused add
// it's cleared, as the askama page does, and the list only has masked numbers.
import { useEffect, useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { Funding as Data } from "../api/generated/Funding";
import type { FundingRow } from "../api/generated/FundingRow";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts/external";
const API = `${BASE}/api/accounts`;
const BILL_PAYMENT = "/money/bill-payments";

type Kind = "us_bank" | "uk_bank" | "eu_bank" | "other_bank";
const KINDS: { kind: Kind; label: string; currency?: string; number: string }[] = [
  { kind: "us_bank", label: "US bank", currency: "USD", number: "Account number" },
  { kind: "uk_bank", label: "UK bank", currency: "GBP", number: "Account number" },
  { kind: "eu_bank", label: "EU bank (SEPA)", currency: "EUR", number: "IBAN" },
  { kind: "other_bank", label: "Other country", number: "Account number" },
];
const STATUSES = [
  { label: "All", status: "" },
  { label: "Active", status: "active" },
  { label: "Frozen", status: "frozen" },
  { label: "Closed", status: "closed" },
];

type Notice = { text: string; isError: boolean };

/** What a failed write says. */
function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

export function Funding() {
  const [params] = useSearchParams();
  const status = params.get("status") ?? "";
  const asked = params.get("new");
  // Cards used to be added here (old links): a card is a bill now.
  useEffect(() => {
    if (asked === "card") window.location.replace(`${BILL_PAYMENT}/bills?add=1#open`);
  }, [asked]);
  const list = useQuery({
    queryKey: ["funding", status],
    queryFn: () => api.get<Data>(status ? `${API}?status=${encodeURIComponent(status)}` : API),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  const { data, error } = list;
  return (
    <Layout base={BASE} title="Funding accounts">
      <h1>Funding accounts</h1>
      <p className="muted">
        {data?.admin ? "Everyone's accounts" : "Your accounts"} at other banks that the Bank's own accounts pay and
        are paid by, in <a href="/money/transfers">Funds Transfer</a>. The Bank's own accounts are in{" "}
        <a href="/accounts">Account Management</a>. They're only for moving money in and out: bills, and cards
        issued elsewhere, are added in <a href={`${BILL_PAYMENT}/bills`}>Bill Payment</a> and paid from your accounts
        at this Bank.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      {error ? (
        <ErrorCard error={error} back={{ href: "/accounts", label: "Account Management" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <AddForm
            data={data}
            initial={KINDS.some((k) => k.kind === asked) ? (asked as Kind) : null}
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

const blank = (kind: Kind) => ({
  kind,
  name: "",
  currency: KINDS.find((k) => k.kind === kind)!.currency ?? "CAD",
  routing_number: "",
  account_type: "checking",
  sort_code: "",
  bic: "",
  country: "",
  account_number: "",
  iban: "",
  owner: "",
});

function AddForm({
  data,
  initial,
  onDone,
}: {
  data: Data;
  initial: Kind | null;
  onDone: (n: Notice | null) => void;
}) {
  const queries = useQueryClient();
  const [open, setOpen] = useState(initial != null);
  const [form, setForm] = useState(blank(initial ?? "us_bank"));
  const [problem, setProblem] = useState<string | null>(null);
  const kind = KINDS.find((k) => k.kind === form.kind)!;
  const add = useMutation({
    mutationFn: () => api.post<Done>(API, { ...form, currency: kind.currency ?? form.currency }),
    onSuccess: (done) => {
      setProblem(null);
      setForm(blank(form.kind));
      setOpen(false);
      onDone({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["funding"] });
    },
    // For safety the number isn't kept: it's typed again.
    onError: (e) => {
      setProblem(said(e));
      setForm((f) => ({ ...f, account_number: "", iban: "" }));
    },
  });
  const field =
    (name: keyof ReturnType<typeof blank>) =>
    (e: { target: { value: string } }) =>
      setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onDone(null);
    add.mutate();
  };
  return (
    <details className="card new-form" id="open" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>+ Add account</summary>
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
              setForm((f) => ({ ...blank(k.kind), name: f.name, owner: f.owner }));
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
        {form.kind === "us_bank" && (
          <>
            <label>
              Routing number <span className="hint">9 digits</span>
              <input
                value={form.routing_number}
                onChange={field("routing_number")}
                inputMode="numeric"
                maxLength={11}
                pattern="\s*[0-9]{9}\s*"
                title="9 digits"
                placeholder="e.g. 021000021"
                required
              />
            </label>
            <Number label={kind.number} hint="4–17 digits" value={form.account_number} onChange={field("account_number")} max={25} numeric placeholder="e.g. 123456789" />
            <label>
              Account type
              <select value={form.account_type} onChange={field("account_type")}>
                <option value="checking">Checking</option>
                <option value="savings">Savings</option>
              </select>
            </label>
          </>
        )}
        {form.kind === "uk_bank" && (
          <>
            <label>
              Sort code <span className="hint">6 digits</span>
              <input value={form.sort_code} onChange={field("sort_code")} inputMode="numeric" maxLength={8} placeholder="e.g. 12-34-56" required />
            </label>
            <Number label={kind.number} hint="8 digits" value={form.account_number} onChange={field("account_number")} max={12} numeric placeholder="e.g. 31415926" />
          </>
        )}
        {form.kind === "eu_bank" && (
          <>
            <Number label={kind.number} hint="SEPA country" value={form.iban} onChange={field("iban")} max={42} upper placeholder="e.g. DE89 3704 0044 0532 0130 00" />
            <label>
              BIC <span className="hint">optional</span>
              <input value={form.bic} onChange={field("bic")} maxLength={11} placeholder="e.g. COBADEFFXXX" className="upper" />
            </label>
          </>
        )}
        {form.kind === "other_bank" && (
          <>
            <label>
              Country <span className="hint">2 letters, not US, UK or SEPA</span>
              <input
                value={form.country}
                onChange={field("country")}
                maxLength={2}
                pattern="[A-Za-z]{2}"
                title="2-letter country code, e.g. CA"
                placeholder="e.g. CA"
                required
                className="upper"
              />
            </label>
            <label>
              BIC <span className="hint">of the bank, in that country</span>
              <input value={form.bic} onChange={field("bic")} maxLength={11} placeholder="e.g. ROYCCAT2XXX" required className="upper" />
            </label>
            <Number label={kind.number} hint="4–34 letters or digits" value={form.account_number} onChange={field("account_number")} max={40} upper placeholder="e.g. 0012345678" />
          </>
        )}
        {kind.currency ? (
          <label>
            Currency <span className="fixed-value">{kind.currency}</span>
          </label>
        ) : (
          <label>
            Currency <span className="hint">paid by wire</span>
            <select value={form.currency} onChange={field("currency")}>
              {data.wire_currencies.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
          </label>
        )}
        <p className="wide muted sensitive-note">
          The {kind.number.toLowerCase()} is encrypted as soon as it reaches the Broker and from then on only shown as Xs
          and its last 4 characters. It's only decrypted to write the transaction files sent to the banks.
          {problem && " For your safety it isn't filled in again: please re-type it."}
        </p>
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
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Adding…" : "Add account"}
          </button>
        </div>
      </form>
    </details>
  );
}

/** The account number or IBAN: never filled in by the browser, nor kept after a refusal. */
function Number(props: {
  label: string;
  hint: string;
  value: string;
  onChange: (e: { target: { value: string } }) => void;
  max: number;
  numeric?: boolean;
  upper?: boolean;
  placeholder: string;
}) {
  return (
    <label>
      {props.label} <span className="hint">{props.hint}</span>
      <input
        value={props.value}
        onChange={props.onChange}
        inputMode={props.numeric ? "numeric" : undefined}
        maxLength={props.max}
        placeholder={props.placeholder}
        required
        autoComplete="off"
        className={props.upper ? "upper" : undefined}
      />
    </label>
  );
}

function Rows({ data, onDone }: { data: Data; onDone: (n: Notice | null) => void }) {
  if (data.rows.length === 0) {
    return (
      <section className="card flush">
        <p className="empty muted">
          {data.filter ? `No ${data.filter} accounts.` : 'No funding accounts yet. Use "+ Add account" above to add one.'}
        </p>
      </section>
    );
  }
  const columns = data.admin ? 10 : 9;
  return (
    <section className="card flush">
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th>Reference</th>
              <th>Holder</th>
              <th>Kind</th>
              <th>Bank code</th>
              <th>Number</th>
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
              <AccountRow key={a.id} a={a} admin={data.admin} columns={columns} onDone={onDone} />
            ))}
          </tbody>
        </table>
      </div>
      {data.rows.length >= data.limit && <p className="muted table-note">Showing the latest {data.limit}.</p>}
    </section>
  );
}

function AccountRow({
  a,
  admin,
  columns,
  onDone,
}: {
  a: FundingRow;
  admin: boolean;
  columns: number;
  onDone: (n: Notice | null) => void;
}) {
  const queries = useQueryClient();
  const [owner, setOwner] = useState("");
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${a.id}/${w.path}`, w.body),
    onSuccess: (done) => {
      onDone({ text: done.message, isError: false });
      setOwner("");
    },
    onError: (e) => onDone({ text: said(e), isError: true }),
    // Either way the list is shown as it now is.
    onSettled: () => void queries.invalidateQueries({ queryKey: ["funding"] }),
  });
  const status = (next: string) => write.mutate({ path: "status", body: { status: next } });
  return (
    <>
      {a.head && (
        <tr className="owner-group">
          <th colSpan={columns} scope="rowgroup">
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
          <code>{a.account_ref}</code>
        </td>
        <td>{a.name}</td>
        <td>{a.kind}</td>
        <td className="nowrap">
          {a.bank_code && (
            <>
              <span className="muted">{a.bank_code_label}</span> <code>{a.bank_code}</code>
            </>
          )}
        </td>
        <td>
          <span className="masked">{a.number}</span>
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
