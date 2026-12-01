// The instructions page of Funds Transfer (/money/transfers), Disbursements
// (/money/disbursements) and Bill Payment (/money/bill-payments): the list with status
// tabs, the new-instruction form, Change and Cancel for a pending one not yet being sent,
// and a payee abroad's quote to confirm. From {base}/api/{slug}; the same pages as
// crates/common/templates/instructions.html and quote.html.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useLocation, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { FxQuote } from "../api/generated/FxQuote";
import type { InstructionRow } from "../api/generated/InstructionRow";
import type { InstructionStep } from "../api/generated/InstructionStep";
import type { Instructions as Data } from "../api/generated/Instructions";
import { DateField } from "../DateField";
import { ErrorCard, Layout } from "../Layout";

/** Each app's page, by its base: which instructions its API path names. */
const SLUGS: Record<string, string> = {
  "/money/transfers": "transfers",
  "/money/disbursements": "disbursements",
  "/money/bill-payments": "bill-payments",
};
const STATUSES = ["", "pending", "submitted", "completed", "failed", "cancelled"];
const tabLabel = (s: string) => (s ? s[0].toUpperCase() + s.slice(1) : "All");

type Notice = { text: string; isError: boolean };
type Form = {
  amount: string;
  currency: string;
  debtor_account: string;
  creditor_account: string;
  reference: string;
  /** "2026-12-07"; empty until the page knows the earliest, then that. */
  payment_date: string;
  idempotency_key: string;
};

/** One per form: the same form sent twice (or confirmed twice) makes one instruction. */
function newKey(): string {
  if (globalThis.crypto?.randomUUID) return globalThis.crypto.randomUUID();
  return Array.from({ length: 32 }, () => Math.floor(Math.random() * 16).toString(16)).join("");
}

const blank = (): Form => ({
  amount: "",
  currency: "USD",
  debtor_account: "",
  creditor_account: "",
  reference: "",
  payment_date: "",
  idempotency_key: newKey(),
});

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

export function Instructions() {
  const base = useLocation().pathname.replace(/\/$/, "");
  const slug = SLUGS[base] ?? "";
  const api_path = `${base}/api/${slug}`;
  const [params] = useSearchParams();
  const status = params.get("status") ?? "";
  const { data, error } = useQuery({
    queryKey: ["instructions", base, status],
    queryFn: () => api.get<Data>(status ? `${api_path}?status=${encodeURIComponent(status)}` : api_path),
  });
  const queries = useQueryClient();
  const [notice, setNotice] = useState<Notice | null>(null);
  const [form, setForm] = useState<Form>(blank);
  const [problem, setProblem] = useState<string | null>(null);
  const [quote, setQuote] = useState<{ quote: FxQuote; notice: string | null } | null>(null);

  // What a create or a confirm led to: made, a quote to confirm, or refused (the form
  // comes back with what was typed, and why).
  const answered = {
    onSuccess: (step: InstructionStep) => {
      if (step.step === "quote") {
        setQuote({ quote: step.quote, notice: step.notice });
        return;
      }
      setQuote(null);
      setProblem(null);
      setForm(blank());
      setNotice({ text: step.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["instructions", base] });
    },
    onError: (e: unknown) => {
      setQuote(null);
      setProblem(said(e));
    },
  };
  const create = useMutation({
    mutationFn: (body: Form) => api.post<InstructionStep>(api_path, body),
    ...answered,
  });
  const confirm = useMutation({
    mutationFn: (q: FxQuote) =>
      api.post<InstructionStep>(`${api_path}/confirm`, {
        quote_id: q.quote_id,
        amount_minor: q.amount_minor,
        currency: q.currency,
        debtor_account: q.debtor_account,
        creditor_account: q.creditor_account,
        reference: q.reference,
        payment_date: q.payment_date,
        idempotency_key: q.idempotency_key,
      }),
    ...answered,
  });

  const title = quote ? `Confirm ${data?.mixed ? "payment" : (data?.noun ?? "").toLowerCase()}` : (data?.plural ?? "");
  return (
    <Layout base={base} title={title || "…"}>
      {error ? (
        <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : quote ? (
        <QuoteCard
          data={data}
          quote={quote.quote}
          notice={quote.notice}
          busy={confirm.isPending}
          onConfirm={() => confirm.mutate(quote.quote)}
          onCancel={() => setQuote(null)}
        />
      ) : (
        <>
          <h1>{data.plural}</h1>
          {notice && (
            <p className={`notice${notice.isError ? " error" : ""}`} role="status">
              {notice.text}
            </p>
          )}
          <NewInstruction
            data={data}
            form={form}
            setForm={setForm}
            problem={problem}
            busy={create.isPending}
            onSubmit={(date) => {
              setNotice(null);
              create.mutate({ ...form, payment_date: date });
            }}
          />
          <nav className="tabs" aria-label="Filter by status">
            {STATUSES.map((s) => (
              <Link
                key={s || "all"}
                to={s ? `?status=${s}` : "."}
                className={s === status ? "active" : undefined}
                aria-current={s === status ? "page" : undefined}
                onClick={() => setNotice(null)}
              >
                {tabLabel(s)}
              </Link>
            ))}
          </nav>
          <Rows data={data} apiPath={api_path} base={base} say={setNotice} />
        </>
      )}
    </Layout>
  );
}

function NewInstruction({
  data,
  form,
  setForm,
  problem,
  busy,
  onSubmit,
}: {
  data: Data;
  form: Form;
  setForm: (f: (old: Form) => Form) => void;
  problem: string | null;
  busy: boolean;
  onSubmit: (paymentDate: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const field = (name: keyof Form) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  // What's sent is the date shown: the earliest, until one is picked.
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onSubmit(date);
  };
  const noun = data.noun.toLowerCase();
  // A check is mailed 5 weekdays ahead: paying a biller by check moves the earliest on.
  const byCheck = data.to_choices.some((c) => c.account_ref === form.creditor_account && c.by_check);
  const min = byCheck ? data.earliest_check : data.earliest;
  const date = form.payment_date && form.payment_date >= min ? form.payment_date : min;
  return (
    <details
      className="card new-form"
      open={open || problem != null}
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary>+ New {noun}</summary>
      {problem && <p className="form-error">{problem}</p>}
      <form onSubmit={submit} className="form-grid" autoComplete="off">
        <label>
          Amount
          <input value={form.amount} onChange={field("amount")} inputMode="decimal" placeholder="125.50" required />
        </label>
        <label>
          Currency
          <input
            value={form.currency}
            onChange={field("currency")}
            maxLength={3}
            pattern="[A-Za-z]{3}"
            title="3-letter code, e.g. USD"
            required
            className="upper"
          />
        </label>
        <label className="wide">
          {data.from_label} <span className="hint">debtor</span>
          <select value={form.debtor_account} onChange={field("debtor_account")} required>
            <option value="">Choose an account…</option>
            {data.from_choices.map((c) => (
              <option key={c.account_ref} value={c.account_ref}>
                {c.label}
              </option>
            ))}
          </select>
        </label>
        <label className="wide">
          {data.to_label}{" "}
          <span className="hint">
            creditor
            {data.add_account && (
              <>
                {" · "}
                <a href={data.add_account.href}>{data.add_account.label}</a>
              </>
            )}
          </span>
          <select value={form.creditor_account} onChange={field("creditor_account")} required>
            <option value="">Choose an account…</option>
            {data.to_choices.map((c) => (
              <option key={c.account_ref} value={c.account_ref}>
                {c.label}
              </option>
            ))}
          </select>
        </label>
        <div className="wide">
          <DateField
            label="Payment date"
            hint={byCheck ? "mailed as a check 5 weekdays ahead" : "weekdays, from the next one"}
            value={date}
            min={min}
            max={data.latest}
            onChange={(d) => setForm((f) => ({ ...f, payment_date: d }))}
          />
        </div>
        <label className="wide">
          Reference <span className="hint">optional</span>
          <input
            value={form.reference}
            onChange={field("reference")}
            maxLength={140}
            placeholder={data.reference_placeholder}
          />
        </label>
        <div className="wide">
          <button type="submit" disabled={busy}>
            {busy ? "Creating…" : `Create ${noun}`}
          </button>
        </div>
        <p className="wide muted form-note">
          <Note text={data.form_note} />
        </p>
      </form>
    </details>
  );
}

/** A form note: plain text, where `[label](/path)` is a link to one of the Bank's own
 * paths. Drawn as text and links, never as HTML. */
export function Note({ text }: { text: string }) {
  const parts: (string | { label: string; href: string })[] = [];
  const link = /\[([^\]]+)\]\((\/[^)\s]*)\)/g;
  let at = 0;
  for (const m of text.matchAll(link)) {
    const href = m[2];
    if (href.startsWith("//") || href.includes("\\")) continue;
    parts.push(text.slice(at, m.index), { label: m[1], href });
    at = m.index + m[0].length;
  }
  parts.push(text.slice(at));
  return (
    <>
      {parts.map((p, i) => (typeof p === "string" ? p : <a key={i} href={p.href}>{p.label}</a>))}
    </>
  );
}

function Rows({
  data,
  apiPath,
  base,
  say,
}: {
  data: Data;
  apiPath: string;
  base: string;
  say: (n: Notice | null) => void;
}) {
  if (data.rows.length === 0) {
    return (
      <section className="card flush">
        <p className="empty muted">
          {data.filter
            ? `No ${data.filter} ${data.slug}.`
            : `No ${data.slug} yet. Use "+ New ${data.noun.toLowerCase()}" above to create one.`}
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
              <th>#</th>
              {data.mixed && <th>Kind</th>}
              <th>Created (UTC)</th>
              <th>From → To</th>
              <th>Reference</th>
              <th>Pay date</th>
              <th>Rail</th>
              <th className="num">Amount</th>
              <th>Status</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {data.rows.map((p) => (
              <Row key={p.id} p={p} data={data} apiPath={apiPath} base={base} say={say} />
            ))}
          </tbody>
        </table>
      </div>
      {data.rows.length >= data.limit && <p className="muted table-note">Showing the latest {data.limit}.</p>}
    </section>
  );
}

function Row({
  p,
  data,
  apiPath,
  base,
  say,
}: {
  p: InstructionRow;
  data: Data;
  apiPath: string;
  base: string;
  say: (n: Notice | null) => void;
}) {
  const mixed = data.mixed;
  const queries = useQueryClient();
  const [editing, setEditing] = useState(false);
  const cancel = useMutation({
    mutationFn: () => api.post<Done>(`${apiPath}/${p.id}/cancel`, {}),
    onSuccess: (done) => say({ text: done.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["instructions", base] }),
  });
  return (
    <>
      <tr>
        <td className="muted">{p.id}</td>
        {mixed && <td>{p.kind}</td>}
        <td className="nowrap">
          {p.created}
          <div className="muted">by {p.submitted_by}</div>
        </td>
        <td>
          <div>
            <code>{p.from.account_ref}</code> {p.from.detail && <span className="muted">{p.from.detail}</span>}
          </div>
          <div>
            → <code>{p.to.account_ref}</code> {p.to.detail && <span className="muted">{p.to.detail}</span>}
          </div>
        </td>
        <td>{p.reference}</td>
        <td className="nowrap">{p.payment_date}</td>
        <td className="nowrap">
          {p.rail}
          {p.batch && (
            <div className="muted">
              <a href={`/money/settlement/batches/${p.batch}`}>batch #{p.batch}</a>
            </div>
          )}
        </td>
        <td className="num nowrap">
          <strong>{p.amount}</strong> {p.currency}
          {p.fx_note && <div className="muted fx-note">{p.fx_note}</div>}
        </td>
        <td>
          <span className={`status status-${p.status}`}>{p.status}</span>
          {p.failure_reason && <div className="muted failure-reason">{p.failure_reason}</div>}
        </td>
        <td className="row-actions">
          {p.can_change && (
            <button className="small secondary" aria-expanded={editing} onClick={() => setEditing((e) => !e)}>
              Change
            </button>
          )}{" "}
          {p.can_cancel ? (
            <button className="small secondary" disabled={cancel.isPending} onClick={() => cancel.mutate()}>
              Cancel
            </button>
          ) : (
            // Its file has gone to the bank; the answer is recorded in the Settlement app.
            p.awaiting_bank && <span className="muted">Awaiting the bank</span>
          )}
        </td>
      </tr>
      {editing && (
        <tr className="change-row">
          <td colSpan={mixed ? 10 : 9}>
            <ChangeForm p={p} data={data} apiPath={apiPath} base={base} say={say} done={() => setEditing(false)} />
          </td>
        </tr>
      )}
    </>
  );
}

/** A pending one's new amount or date (nothing else can change), kept under its number. */
function ChangeForm({
  p,
  data,
  apiPath,
  base,
  say,
  done,
}: {
  p: InstructionRow;
  data: Data;
  apiPath: string;
  base: string;
  say: (n: Notice | null) => void;
  done: () => void;
}) {
  const queries = useQueryClient();
  const [amount, setAmount] = useState(p.amount_plain);
  const [date, setDate] = useState(p.payment_date_iso);
  const [problem, setProblem] = useState<string | null>(null);
  const min = p.by_check ? data.earliest_check : data.earliest;
  const save = useMutation({
    mutationFn: () => api.post<Done>(`${apiPath}/${p.id}/change`, { amount, payment_date: date }),
    onSuccess: (d) => {
      say({ text: d.message, isError: false });
      done();
      void queries.invalidateQueries({ queryKey: ["instructions", base] });
    },
    onError: (e) => setProblem(said(e)),
  });
  return (
    <form
      className="change-form"
      aria-label={`Change #${p.id}`}
      onSubmit={(e) => {
        e.preventDefault();
        setProblem(null);
        save.mutate();
      }}
    >
      {problem && <p className="form-error">{problem}</p>}
      <label>
        New amount <span className="hint">{p.currency}</span>
        <input value={amount} onChange={(e) => setAmount(e.target.value)} inputMode="decimal" required />
      </label>
      <DateField label="New payment date" value={date} min={min} max={data.latest} onChange={setDate} />
      <div className="inline-form">
        <button type="submit" disabled={save.isPending}>
          {save.isPending ? "Saving…" : "Save change"}
        </button>
        <button type="button" className="secondary" onClick={done}>
          Close
        </button>
      </div>
      <p className="muted">
        Only the amount and the date can change, until the weekday before it's sent. To pay someone else, cancel it
        and make a new one.
      </p>
    </form>
  );
}

function QuoteCard({
  data,
  quote: q,
  notice,
  busy,
  onConfirm,
  onCancel,
}: {
  data: Data;
  quote: FxQuote;
  notice: string | null;
  busy: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const noun = data.mixed ? "payment" : data.noun.toLowerCase();
  return (
    <>
      <h1>Confirm {noun} abroad</h1>
      <p className="muted">Paid through the Bank's correspondent bank, at the rate below.</p>
      {notice && (
        <p className="notice error" role="status">
          {notice}
        </p>
      )}
      <section className="card">
        <dl className="quote">
          <dt>From</dt>
          <dd>
            <code>{q.debtor_account}</code> <span className="muted">{q.from}</span>
          </dd>
          <dt>To</dt>
          <dd>
            <code>{q.creditor_account}</code> <span className="muted">{q.to}</span>
          </dd>
          <dt>You send</dt>
          <dd>
            {q.send} {q.source_currency}
          </dd>
          <dt>Fee</dt>
          <dd>
            {q.fee} {q.source_currency}{" "}
            <span className="muted">(the Bank's flat fee for a {q.rail_short} payment)</span>
          </dd>
          <dt>Total from your account</dt>
          <dd>
            <strong>{q.total}</strong> {q.source_currency}
          </dd>
          <dt>They receive</dt>
          <dd>
            <strong>{q.receive}</strong> {q.target_currency}
          </dd>
          <dt>Rate today</dt>
          <dd>
            1 {q.source_currency} = {q.rate} {q.target_currency}{" "}
            <span className="muted">
              (mid-market {q.mid_rate}, less the Bank's {q.margin})
            </span>
          </dd>
          <dt>Payment date</dt>
          <dd>{q.payment_date || "the next weekday"}</dd>
          <dt>Goes by</dt>
          <dd>{q.rail}</dd>
          {q.reference && (
            <>
              <dt>Reference</dt>
              <dd>{q.reference}</dd>
            </>
          )}
        </dl>
        <p>
          <strong>This is an estimate.</strong> The rate is fixed when the payment is sent, the weekday before its
          date: they receive exactly {q.receive} {q.target_currency}, and the dollars it costs may differ a little
          (the fee doesn't). Confirm by <strong>{q.expires} UTC</strong> (two minutes from the quote); after that,
          you'll be offered a new one.
        </p>
        <div className="inline-form">
          <button onClick={onConfirm} disabled={busy}>
            {busy ? "Paying…" : "Confirm and pay"}
          </button>
          <button className="secondary" onClick={onCancel} disabled={busy}>
            Cancel
          </button>
        </div>
      </section>
    </>
  );
}
