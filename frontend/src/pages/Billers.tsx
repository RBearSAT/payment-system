// Billers (/money/bill-payments/billers): the directory: search it, add a biller, a
// user's own billers waiting for review, and an admin's whole directory with its tabs
// and actions (clear for electronic payment, merge, edit), from
// /money/bill-payments/api. The same page as
// services/bill-payment-app/templates/billers.html (that app is now part of instruction-app).
//
// A biller's account number is sent once and never shown again (only masked).
import { useState, type FormEvent, type ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { Choice } from "../api/generated/Choice";
import type { Directory } from "../api/generated/Directory";
import type { DirectoryBiller } from "../api/generated/DirectoryBiller";
import type { Done } from "../api/generated/Done";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money/bill-payments";
const API = `${BASE}/api`;
const TABS = [
  { label: "All", status: "" },
  { label: "Waiting for review", status: "review" },
  { label: "Active", status: "active" },
  { label: "Retired", status: "retired" },
];

type Notice = { text: string; isError: boolean };
type Say = (n: Notice | null) => void;

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

/** A write to the directory: then it's shown as it now is, and what happened is said. */
function useWrite(say: Say, done?: () => void) {
  const queries = useQueryClient();
  return useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${w.path}`, w.body),
    onSuccess: (d) => {
      say({ text: d.message, isError: false });
      done?.();
    },
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["directory"] }),
  });
}

export function Billers() {
  const [params, setParams] = useSearchParams();
  const q = params.get("q")?.trim() ?? "";
  const status = params.get("status") ?? "";
  const [typed, setTyped] = useState(q);
  const [notice, setNotice] = useState<Notice | null>(null);
  const dir = useQuery({
    queryKey: ["directory", q, status],
    queryFn: () =>
      api.get<Directory>(`${API}/directory?q=${encodeURIComponent(q)}&status=${encodeURIComponent(status)}`),
  });
  const { data, error } = dir;
  // A search the Broker refused (too short, say) is said on the page, not as an error card.
  const searchError = error instanceof ApiFailure && error.status === 400 && q !== "" ? error.message : null;
  return (
    <Layout base={BASE} title="Billers">
      <h1>Billers</h1>
      <p className="muted">
        The directory of companies people pay bills to. The billers in it are paid electronically (ACH) and shared by
        everyone. A biller you add yourself has only a mailing address: it's paid by check, and only you can find it,
        until the Bank reviews it and adds its bank details; then it's paid electronically and shared. Add your own
        account with one on the <a href={`${BASE}/bills`}>My bills</a> tab.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      <form
        className="card form-grid accounts-form"
        role="search"
        onSubmit={(e) => {
          e.preventDefault();
          setNotice(null);
          setParams(typed.trim() ? { q: typed.trim() } : {});
        }}
      >
        <label className="wide">
          Search <span className="hint">at least 2 characters of a biller's name</span>
          <input
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            maxLength={60}
            placeholder="e.g. Water"
            minLength={2}
            required={!data?.admin}
          />
        </label>
        <div className="wide">
          <button type="submit">Search</button>
          {q !== "" && data?.admin && (
            <>
              {" "}
              <Link to="." onClick={() => setTyped("")}>
                Show all
              </Link>
            </>
          )}
        </div>
      </form>
      {searchError && (
        <p className="notice error" role="status">
          {searchError}
        </p>
      )}
      {error && !searchError ? (
        <ErrorCard error={error} back={{ href: BASE, label: "Bill Payment" }} />
      ) : !data ? (
        !searchError && <p className="muted">Loading…</p>
      ) : (
        <>
          <AddBiller d={data} say={setNotice} />
          {data.mine.length > 0 && <Mine rows={data.mine} />}
          {data.admin && !data.searched && (
            <nav className="tabs" aria-label="Filter by status">
              {TABS.map((t) => (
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
          )}
          {(data.searched || data.admin) && <Rows d={data} say={setNotice} />}
        </>
      )}
    </Layout>
  );
}

const empty = {
  name: "",
  category: "",
  line1: "",
  line2: "",
  city: "",
  state: "",
  postal_code: "",
  routing_number: "",
  account_number: "",
  account_type: "",
};

function AddBiller({ d, say }: { d: Directory; say: Say }) {
  const [open, setOpen] = useState(typeof window !== "undefined" && window.location.hash === "#add");
  const [form, setForm] = useState(empty);
  const [problem, setProblem] = useState<string | null>(null);
  const queries = useQueryClient();
  const add = useMutation({
    mutationFn: () => api.post<Done>(`${API}/billers`, form),
    onSuccess: (done) => {
      setProblem(null);
      setForm(empty);
      setOpen(false);
      say({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["directory"] });
    },
    onError: (e) => {
      setProblem(said(e));
      setForm((f) => ({ ...f, account_number: "" }));
    },
  });
  const field = (name: keyof typeof empty) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    add.mutate();
  };
  return (
    <details className="card new-form" id="add" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>+ Add a biller</summary>
      {problem && <p className="form-error">{problem}</p>}
      <form onSubmit={submit} className="form-grid accounts-form" autoComplete="off">
        <label>
          Name
          <input value={form.name} onChange={field("name")} maxLength={60} placeholder="e.g. Clearwater Utilities" required />
        </label>
        <label>
          Kind
          <Select value={form.category} onChange={field("category")} choices={d.categories} required />
        </label>
        <Address form={form} field={field} />
        {d.admin ? (
          <fieldset className="wide">
            <legend>
              Bank details <span className="hint">optional: with them it's paid by ACH</span>
            </legend>
            <Bank form={form} field={field} types={d.account_types} />
          </fieldset>
        ) : (
          <p className="wide muted">
            It's added for you only, paid by check. Once the Bank has reviewed it and added its bank details, it's paid
            electronically and everyone can find it.
          </p>
        )}
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Adding…" : "Add biller"}
          </button>
        </div>
      </form>
    </details>
  );
}

type Field = (name: keyof typeof empty) => (e: { target: { value: string } }) => void;

function Address({ form, field, wide = true }: { form: typeof empty; field: Field; wide?: boolean }) {
  return (
    <>
      <label className={wide ? "wide" : undefined}>
        Street address {wide && <span className="hint">where its payments are mailed</span>}
        <input value={form.line1} onChange={field("line1")} maxLength={60} placeholder={wide ? "e.g. PO Box 2200" : undefined} required />
      </label>
      <label className={wide ? "wide" : undefined}>
        Address line 2 {wide && <span className="hint">optional</span>}
        <input value={form.line2} onChange={field("line2")} maxLength={60} />
      </label>
      <label>
        City <input value={form.city} onChange={field("city")} maxLength={40} required />
      </label>
      <label>
        State{" "}
        <input value={form.state} onChange={field("state")} maxLength={2} placeholder={wide ? "CA" : undefined} required className="upper" />
      </label>
      <label>
        ZIP code{" "}
        <input value={form.postal_code} onChange={field("postal_code")} maxLength={10} placeholder={wide ? "94105" : undefined} required inputMode="numeric" />
      </label>
    </>
  );
}

function Bank({
  form,
  field,
  types,
  required = false,
  routingLabel = "Routing number",
  routingHint,
}: {
  form: typeof empty;
  field: Field;
  types: Choice[];
  required?: boolean;
  routingLabel?: string;
  routingHint?: string;
}) {
  return (
    <>
      <label>
        {routingLabel} {routingHint && <span className="hint">{routingHint}</span>}
        <input value={form.routing_number} onChange={field("routing_number")} maxLength={9} inputMode="numeric" required={required} />
      </label>
      <label>
        Account number{" "}
        <input
          value={form.account_number}
          onChange={field("account_number")}
          maxLength={17}
          inputMode="numeric"
          autoComplete="off"
          required={required}
        />
      </label>
      <label>
        Account type <Select value={form.account_type} onChange={field("account_type")} choices={types} required={required} />
      </label>
    </>
  );
}

function Select({
  value,
  onChange,
  choices,
  required,
  choose = true,
}: {
  value: string;
  onChange: (e: { target: { value: string } }) => void;
  choices: Choice[];
  required?: boolean;
  choose?: boolean;
}) {
  return (
    <select value={value} onChange={onChange} required={required}>
      {choose && <option value="">Choose…</option>}
      {choices.map((c) => (
        <option key={c.value} value={c.value}>
          {c.label}
        </option>
      ))}
    </select>
  );
}

function Mine({ rows }: { rows: DirectoryBiller[] }) {
  return (
    <>
      <h2 className="hub-section">Your billers waiting for review</h2>
      <section className="card flush">
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Biller</th>
                <th>Kind</th>
                <th>Address</th>
                <th>Paid</th>
                <th>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((b) => (
                <tr key={b.id}>
                  <td>{b.name}</td>
                  <td>{b.category}</td>
                  <td>{b.address}</td>
                  <td className="nowrap">{b.paid_by}</td>
                  <td className="row-actions">
                    <AddABill id={b.id} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p className="muted table-note">
          Only you can find these. The Bank reviews each one, adds its bank details and shares it with everyone.
        </p>
      </section>
    </>
  );
}

function AddABill({ id }: { id: string }) {
  return (
    <Link className="button small secondary" to={`${BASE}/bills?biller=${id}#open`}>
      Add a bill
    </Link>
  );
}

function Rows({ d, say }: { d: Directory; say: Say }) {
  if (d.rows.length === 0) {
    return (
      <section className="card flush">
        <p className="empty muted">
          {d.searched
            ? `No biller's name contains "${d.q}".`
            : d.reviewing
              ? "No billers are waiting for review."
              : "No billers."}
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
              <th>Biller</th>
              <th>Kind</th>
              <th>Address</th>
              <th>Paid</th>
              {d.admin && (
                <>
                  <th>Bank details</th>
                  <th>#</th>
                  <th>Added by</th>
                  <th>Status</th>
                </>
              )}
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {d.rows.map((b) => (
              <BillerRow key={b.id} b={b} d={d} say={say} />
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function BillerRow({ b, d, say }: { b: DirectoryBiller; d: Directory; say: Say }) {
  return (
    <tr>
      <td>{b.name}</td>
      <td>{b.category}</td>
      <td>{b.address}</td>
      <td className="nowrap">{b.paid_by}</td>
      {d.admin && (
        <>
          <td className="nowrap">
            {b.electronic ? <span className="masked">{b.bank}</span> : <span className="muted">none</span>}
          </td>
          <td className="muted">{b.id}</td>
          <td>
            {b.added_by ? b.added_by : <span className="muted">shared</span>}
            {b.duplicate_of && <div className="muted">likely a copy of biller {b.duplicate_of}</div>}
          </td>
          <td>
            {b.retired ? (
              <span className="status status-closed">retired</span>
            ) : (
              <span className="status status-active">active</span>
            )}
          </td>
        </>
      )}
      <td className="row-actions">
        {!b.retired && <AddABill id={b.id} />}
        {d.admin && !b.retired && !b.electronic && (
          // Reviewing a private biller: share it (bank details), or merge it into the shared one it copies.
          <>
            <Clear b={b} d={d} say={say} />
            <MergeInto b={b} say={say} />
          </>
        )}
        {d.admin && <Edit b={b} d={d} say={say} />}
      </td>
    </tr>
  );
}

/** One of a row's actions: a summary that opens a small form. */
function Action({
  label,
  className,
  open,
  children,
}: {
  label: string;
  className: string;
  open?: boolean;
  children: ReactNode;
}) {
  return (
    <details className="confirm" open={open}>
      <summary className={className}>{label}</summary>
      {children}
    </details>
  );
}

function Clear({ b, d, say }: { b: DirectoryBiller; d: Directory; say: Say }) {
  const [form, setForm] = useState(empty);
  const write = useWrite(say, () => setForm(empty));
  const field: Field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
  return (
    <Action label="Clear for electronic payment…" className="small" open={d.reviewing && b.duplicate_of == null}>
      <form
        className="confirm-box form-grid"
        autoComplete="off"
        onSubmit={(e) => {
          e.preventDefault();
          write.mutate({ path: `billers/${b.id}/clear`, body: form });
        }}
      >
        <Bank form={form} field={field} types={d.account_types} required />
        <button className="small" disabled={write.isPending}>
          Clear and share
        </button>
        <p className="muted">
          It's paid by ACH from now on, everyone can find it, and it no longer belongs to {b.added_by}.
        </p>
      </form>
    </Action>
  );
}

function MergeInto({ b, say }: { b: DirectoryBiller; say: Say }) {
  const [into, setInto] = useState(b.duplicate_of ?? "");
  const write = useWrite(say);
  return (
    <Action label="Merge into…" className="small secondary" open={b.duplicate_of != null}>
      <form
        className="confirm-box"
        onSubmit={(e) => {
          e.preventDefault();
          write.mutate({ path: `billers/${b.id}/merge`, body: { into } });
        }}
      >
        <label>
          Shared biller # <input value={into} onChange={(e) => setInto(e.target.value)} inputMode="numeric" required />
        </label>
        <button className="small" disabled={write.isPending}>
          Merge
        </button>
        <span className="muted">Its bills move there; it's retired.</span>
      </form>
    </Action>
  );
}

function Edit({ b, d, say }: { b: DirectoryBiller; d: Directory; say: Say }) {
  const start = {
    ...empty,
    name: b.name,
    category: b.category_value,
    line1: b.line1,
    line2: b.line2,
    city: b.city,
    state: b.state,
    postal_code: b.postal_code,
  };
  const [form, setForm] = useState(start);
  const [status, setStatus] = useState(b.retired ? "retired" : "active");
  const write = useWrite(say, () => setForm((f) => ({ ...f, routing_number: "", account_number: "", account_type: "" })));
  const field: Field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
  return (
    <Action label="Edit…" className="small secondary">
      <form
        className="confirm-box form-grid"
        autoComplete="off"
        onSubmit={(e) => {
          e.preventDefault();
          write.mutate({ path: `billers/${b.id}`, body: { ...form, status } });
        }}
      >
        <label>
          Name <input value={form.name} onChange={field("name")} maxLength={60} required />
        </label>
        <label>
          Kind <Select value={form.category} onChange={field("category")} choices={d.categories} choose={false} />
        </label>
        <Address form={form} field={field} wide={false} />
        <Bank
          form={form}
          field={field}
          types={d.account_types}
          routingLabel={b.electronic ? "New routing number" : "Routing number"}
          routingHint={b.electronic ? "blank: keep" : "to pay by ACH"}
        />
        <label>
          Status
          <select value={status} onChange={(e) => setStatus(e.target.value)}>
            <option value="active">Active</option>
            <option value="retired">Retired: no new bills or payments</option>
          </select>
        </label>
        <button className="small" disabled={write.isPending}>
          Save
        </button>
      </form>
    </Action>
  );
}
