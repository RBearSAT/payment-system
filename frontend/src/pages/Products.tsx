// Deposit products (/accounts/products): the catalog a deposit opens on, from
// /accounts/api/products. Everyone sees what's offered; an admin also sees retired
// products and every version, adds products and new terms (a new version: deposits
// already open keep theirs), and retires a product or offers it again. A certificate of
// deposit has a term and an early-close penalty instead of a fee and limits.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { ProductRow } from "../api/generated/ProductRow";
import type { Products as Data } from "../api/generated/Products";
import type { TermsForm } from "../api/generated/TermsForm";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts";
const API = `${BASE}/api/products`;
const STATUSES = [
  { label: "All", status: "" },
  { label: "Active", status: "active" },
  { label: "Retired", status: "retired" },
];

type Notice = { text: string; isError: boolean };
type Say = (n: Notice | null) => void;

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}

const noTerms: TermsForm = {
  apy: "",
  monthly_fee: "",
  fee_waiver: "",
  min_opening: "",
  overdraft: "",
  withdrawals: "",
  term_months: "",
  penalty_days: "",
};

/// Which of the terms each kind of product has.
const FIELDS: Record<string, (keyof TermsForm)[]> = {
  checking: ["apy", "monthly_fee", "fee_waiver", "min_opening", "overdraft"],
  savings: ["apy", "monthly_fee", "fee_waiver", "min_opening", "withdrawals"],
  certificate: ["apy", "min_opening", "term_months", "penalty_days"],
};

/// The terms a product of `kind` has: the others blank, whatever was typed in them.
export function termsFor(terms: TermsForm, kind: string): TermsForm {
  const keep = FIELDS[kind] ?? FIELDS.checking;
  const out = { ...noTerms };
  for (const k of keep) out[k] = terms[k];
  return out;
}

export function Products() {
  const [params] = useSearchParams();
  const status = params.get("status") ?? "";
  const { data, error } = useQuery({
    queryKey: ["products", status],
    queryFn: () => api.get<Data>(status ? `${API}?status=${encodeURIComponent(status)}` : API),
  });
  const [notice, setNotice] = useState<Notice | null>(null);
  return (
    <Layout base={BASE} title="Products">
      <h1>Deposit products</h1>
      <p className="muted">
        What a deposit account opens on: its interest, fee, opening deposit and limits. New terms are a new version;
        accounts already open keep the version they're on until an admin moves them.
      </p>
      {notice && (
        <p className={`notice${notice.isError ? " error" : ""}`} role="status">
          {notice.text}
        </p>
      )}
      {error ? (
        <ErrorCard error={error} back={{ href: BASE, label: "Accounts" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          {data.admin && <NewProduct currency={data.currency} say={setNotice} />}
          {data.admin && (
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
          )}
          {data.rows.length === 0 ? (
            <section className="card">
              <p className="empty muted">{data.filter ? `No ${data.filter} products.` : "No products yet."}</p>
            </section>
          ) : (
            data.rows.map((p) => <Product key={p.id} p={p} admin={data.admin} currency={data.currency} say={setNotice} />)
          )}
        </>
      )}
    </Layout>
  );
}

/// The terms' fields, shared by a new product and a new version.
function TermsFields({
  terms,
  set,
  currency,
  kind,
}: {
  terms: TermsForm;
  set: (t: TermsForm) => void;
  currency: string;
  kind: string;
}) {
  const shown = FIELDS[kind] ?? FIELDS.checking;
  const field = (name: keyof TermsForm, label: string, hint: string, placeholder: string) =>
    shown.includes(name) && (
    <label>
      {label} <span className="hint">{hint}</span>
      <input
        value={terms[name]}
        onChange={(e) => set({ ...terms, [name]: e.target.value })}
        inputMode="decimal"
        maxLength={20}
        placeholder={placeholder}
      />
    </label>
  );
  return (
    <>
      {field("apy", "APY", "%", "e.g. 4.25")}
      {field("monthly_fee", "Monthly fee", currency, "blank: none")}
      {field("fee_waiver", "Fee waived from", `${currency} balance`, "blank: never")}
      {field("min_opening", "Minimum opening deposit", currency, "blank: none")}
      {field("overdraft", "Overdraft limit", `${currency}, checking`, "blank: none")}
      {field("withdrawals", "Withdrawals a month", "savings", "blank: no limit")}
      {field("term_months", "Term", "months", "e.g. 12")}
      {field("penalty_days", "Early-close penalty", "days' interest", "e.g. 90")}
    </>
  );
}

function NewProduct({ currency, say }: { currency: string; say: Say }) {
  const queries = useQueryClient();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [kind, setKind] = useState("checking");
  const [terms, setTerms] = useState<TermsForm>(noTerms);
  const [problem, setProblem] = useState<string | null>(null);
  const add = useMutation({
    mutationFn: () => api.post<Done>(API, { name, kind, ...termsFor(terms, kind) }),
    onSuccess: (done) => {
      setProblem(null);
      setName("");
      setTerms(noTerms);
      setOpen(false);
      say({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["products"] });
    },
    onError: (e) => setProblem(said(e)),
  });
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    add.mutate();
  };
  return (
    <details className="card new-form" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>+ Add product</summary>
      {problem && <p className="form-error">{problem}</p>}
      <form onSubmit={submit} className="form-grid accounts-form" autoComplete="off">
        <label>
          Name
          <input value={name} onChange={(e) => setName(e.target.value)} maxLength={60} required placeholder="e.g. High Yield Savings" />
        </label>
        <label>
          Kind
          <select value={kind} onChange={(e) => setKind(e.target.value)}>
            <option value="checking">Checking</option>
            <option value="savings">Savings</option>
            <option value="certificate">Certificate of deposit</option>
          </select>
        </label>
        <TermsFields terms={terms} set={setTerms} currency={currency} kind={kind} />
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Adding…" : "Add product"}
          </button>
        </div>
      </form>
    </details>
  );
}

function Product({ p, admin, currency, say }: { p: ProductRow; admin: boolean; currency: string; say: Say }) {
  const queries = useQueryClient();
  const [terms, setTerms] = useState<TermsForm>(p.current.form);
  const [problem, setProblem] = useState<string | null>(null);
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${p.id}/${w.path}`, w.body),
    onSuccess: (done) => {
      setProblem(null);
      say({ text: done.message, isError: false });
    },
    onError: (e) => setProblem(said(e)),
    onSettled: () => {
      void queries.invalidateQueries({ queryKey: ["products"] });
      void queries.invalidateQueries({ queryKey: ["accounts"] });
    },
  });
  const retired = p.status === "retired";
  const cd = p.kind === "certificate";
  return (
    <section className="card product" aria-label={p.name}>
      <h2>
        {p.name} <span className="muted">· {p.kind_label}</span>
        {retired && <span className="status status-closed"> · retired</span>}
      </h2>
      <p>
        <strong>v{p.current.version}:</strong> {p.current.summary}
      </p>
      {problem && <p className="form-error">{problem}</p>}
      {admin && (
        <>
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Version</th>
                  <th className="num">APY</th>
                  {cd ? (
                    <>
                      <th>Term</th>
                      <th>Early-close penalty</th>
                      <th className="num">Opening deposit</th>
                    </>
                  ) : (
                    <>
                      <th className="num">Monthly fee</th>
                      <th className="num">Waived from</th>
                      <th className="num">Opening deposit</th>
                      <th className="num">Overdraft</th>
                      <th className="num">Withdrawals</th>
                    </>
                  )}
                  <th>Added</th>
                  <th className="num">Open accounts</th>
                </tr>
              </thead>
              <tbody>
                {p.versions.map((v) => (
                  <tr key={v.id}>
                    <td>v{v.version}</td>
                    <td className="num">{v.apy}</td>
                    {cd ? (
                      <>
                        <td>{v.term}</td>
                        <td>{v.penalty}</td>
                        <td className="num">{v.min_opening || "—"}</td>
                      </>
                    ) : (
                      <>
                        <td className="num">{v.monthly_fee || "—"}</td>
                        <td className="num">{v.fee_waiver || "—"}</td>
                        <td className="num">{v.min_opening || "—"}</td>
                        <td className="num">{v.overdraft || "—"}</td>
                        <td className="num">{v.withdrawals || "—"}</td>
                      </>
                    )}
                    <td className="nowrap">{v.created}</td>
                    <td className="num">{v.open_accounts}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className="row-actions">
            <details className="confirm">
              <summary className="small secondary">New terms…</summary>
              <form
                className="confirm-box form-grid accounts-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  say(null);
                  write.mutate({ path: "versions", body: termsFor(terms, p.kind) });
                }}
              >
                <TermsFields terms={terms} set={setTerms} currency={currency} kind={p.kind} />
                <div className="wide">
                  <button className="small" disabled={write.isPending}>
                    Add v{p.current.version + 1}
                  </button>
                </div>
              </form>
            </details>
            {retired ? (
              <button className="small" disabled={write.isPending} onClick={() => write.mutate({ path: "status", body: { status: "active" } })}>
                Offer again
              </button>
            ) : (
              <details className="confirm">
                <summary className="small danger">Retire…</summary>
                <div className="confirm-box">
                  <span>No new accounts open on {p.name}; those on it keep it.</span>
                  <button
                    className="small danger-solid"
                    disabled={write.isPending}
                    onClick={() => write.mutate({ path: "status", body: { status: "retired" } })}
                  >
                    Yes, retire
                  </button>
                </div>
              </details>
            )}
          </div>
        </>
      )}
    </section>
  );
}
