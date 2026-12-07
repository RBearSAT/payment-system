// Account Management (/accounts): the Bank's own accounts (deposits and the credit cards
// it issues), the status tabs, an admin's open-account form and actions (freeze,
// close, cash deposit, card charge, give away), from /accounts/api/accounts. The same
// page as services/account-app/templates/accounts.html. A certificate of deposit shows
// its term, and its owner chooses what happens at maturity or closes it early.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import type { BankAccounts as Data } from "../api/generated/BankAccounts";
import type { BankRow } from "../api/generated/BankRow";
import type { CloseQuoteView } from "../api/generated/CloseQuoteView";
import type { Done } from "../api/generated/Done";
import type { ProductRow } from "../api/generated/ProductRow";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/accounts";
const API = `${BASE}/api/accounts`;
const STATUSES = [
  { label: "All", status: "" },
  { label: "Pending funding", status: "pending_funding" },
  { label: "Active", status: "active" },
  { label: "Dormant", status: "dormant" },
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

const blank = (kind: Kind, products: ProductRow[]) => ({
  kind,
  name: "",
  account_type: "",
  product_id: products[0]?.id ?? "",
  opening_source: "cash",
  opening_amount: "",
  credit_limit: "",
  owner: "",
});
type Form = ReturnType<typeof blank>;

/// What the open form sends: a deposit's product and opening deposit, or a card's limit.
function body(f: Form) {
  return f.kind === "credit_card"
    ? { kind: f.kind, name: f.name, credit_limit: f.credit_limit, owner: f.owner }
    : {
        kind: f.kind,
        name: f.name,
        account_type: f.account_type,
        product_id: f.product_id,
        opening_source: f.opening_source,
        opening_amount: f.opening_amount,
        owner: f.owner,
      };
}

function OpenForm({ data, initial, say }: { data: Data; initial: Kind | null; say: Say }) {
  const queries = useQueryClient();
  const [open, setOpen] = useState(initial != null);
  const [form, setForm] = useState(blank(initial ?? "deposit", data.products));
  const [problem, setProblem] = useState<string | null>(null);
  const add = useMutation({
    mutationFn: () => api.post<Done>(API, body(form)),
    onSuccess: (done) => {
      setProblem(null);
      setForm(blank(form.kind, data.products));
      setOpen(false);
      say({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["accounts"] });
    },
    // Nothing in it is sensitive (the Bank issues the numbers), so it's all kept.
    onError: (e) => setProblem(said(e)),
  });
  const field = (name: keyof Form) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    add.mutate();
  };
  const card = form.kind === "credit_card";
  const product = data.products.find((p) => p.id === form.product_id);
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
          <>
            <label>
              Product
              <select value={form.product_id} onChange={field("product_id")} required>
                {data.products.length === 0 && <option value="">No products are offered</option>}
                {["checking", "savings", "certificate"].map((kind) => {
                  const of = data.products.filter((p) => p.kind === kind);
                  return (
                    of.length > 0 && (
                      <optgroup key={kind} label={of[0].kind_label}>
                        {of.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name}
                          </option>
                        ))}
                      </optgroup>
                    )
                  );
                })}
              </select>
            </label>
            <label>
              Opening deposit{" "}
              <span className="hint">{product?.current.min_opening ? `at least ${product.current.min_opening}` : "optional"}</span>
              <input
                value={form.opening_amount}
                onChange={field("opening_amount")}
                inputMode="decimal"
                maxLength={20}
                placeholder="e.g. 100.00"
                required={!!product?.current.min_opening}
              />
            </label>
            <label>
              From <span className="hint">cash, or the owner's ACC-/EXT-</span>
              <input
                value={form.opening_source}
                onChange={field("opening_source")}
                maxLength={20}
                placeholder="cash"
                autoCapitalize="off"
                spellCheck={false}
              />
            </label>
            {product && (
              <p className="wide muted terms" data-testid="product-terms">
                {product.name} v{product.current.version}: {product.current.summary}.
                {form.opening_source.trim().toLowerCase() !== "cash" &&
                  form.opening_source.trim() !== "" &&
                  !!product.current.min_opening &&
                  " Moved from another account, it's pending funding until the money arrives."}
              </p>
            )}
          </>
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
              <th>Product / limit</th>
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
              <AccountRow key={a.id} a={a} admin={data.admin} products={data.products} rows={data.rows} say={say} />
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
  products,
  rows,
  say,
}: {
  a: BankRow;
  admin: boolean;
  products: ProductRow[];
  rows: BankRow[];
  say: Say;
}) {
  const queries = useQueryClient();
  const [owner, setOwner] = useState("");
  const [version, setVersion] = useState("");
  // Moving keeps a deposit's kind: offer the versions of products like the one it's on.
  const on = products.find((p) => p.versions.some((v) => v.id === a.version_id));
  const moves = products
    .filter((p) => !on || p.kind === on.kind)
    .flatMap((p) => p.versions.filter((v) => v.id !== a.version_id).map((v) => ({ p, v })));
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
        <td className="nowrap">
          {a.product ? (
            <span title={a.terms} className="product">
              {a.product}
            </span>
          ) : (
            a.limit
          )}
          {a.cd && (
            <>
              <br />
              <span className="muted" data-testid="cd-term">
                {a.cd.matures
                  ? `matures ${a.cd.matures} · ${a.cd.at_maturity_label.toLowerCase()}`
                  : "term starts when its opening deposit arrives"}
                {a.cd.grace_through && ` · no penalty through ${a.cd.grace_through}`}
              </span>
            </>
          )}
        </td>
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
          <span className={`status status-${a.status}`}>{a.status.replace("_", " ")}</span>
        </td>
        <td className="row-actions">
          {(a.can_reactivate || a.can_freeze || a.can_unfreeze || a.can_close) && (
            <div>
              {a.can_reactivate && (
                <button
                  className="small"
                  disabled={write.isPending}
                  onClick={() => write.mutate({ path: "reactivate", body: {} })}
                  title="Unused for 12 months: it can receive money, but pays nothing out until it's reactivated"
                >
                  Reactivate
                </button>
              )}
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
          {a.cd?.can_change && <CdActions a={a} rows={rows} say={say} />}
          {admin && a.status === "active" && !a.cd && (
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
          {a.can_move && moves.length > 0 && (
            <details className="confirm">
              <summary className="small secondary">Move to…</summary>
              <form
                className="confirm-box"
                onSubmit={(e) => {
                  e.preventDefault();
                  write.mutate({ path: "product", body: { version_id: version } });
                }}
              >
                <label>
                  Terms{" "}
                  <select value={version} onChange={(e) => setVersion(e.target.value)} required>
                    <option value="">Choose…</option>
                    {moves.map(({ p, v }) => (
                      <option key={v.id} value={v.id} title={v.summary}>
                        {p.name} v{v.version} ({v.apy})
                      </option>
                    ))}
                  </select>
                </label>
                <button className="small" disabled={write.isPending}>
                  Move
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

/// A certificate of deposit's own actions: what happens at maturity, and closing it early
/// (with what that pays, asked for when the box opens). Its money goes only to another
/// open deposit of the same owner.
function CdActions({ a, rows, say }: { a: BankRow; rows: BankRow[]; say: Say }) {
  const queries = useQueryClient();
  const cd = a.cd!;
  const deposits = rows.filter(
    (r) =>
      r.owner === a.owner &&
      r.id !== a.id &&
      !r.cd &&
      !r.is_card &&
      (r.status === "active" || r.status === "dormant"),
  );
  const [choice, setChoice] = useState(cd.at_maturity === "pay_out" ? cd.pay_out_to : "");
  const [payTo, setPayTo] = useState(deposits[0]?.account_ref ?? "");
  const [closing, setClosing] = useState(false);
  const quote = useQuery({
    queryKey: ["accounts", a.id, "certificate"],
    queryFn: () => api.get<CloseQuoteView>(`${API}/${a.id}/certificate`),
    enabled: closing,
  });
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${a.id}/${w.path}`, w.body),
    onSuccess: (done) => say({ text: done.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["accounts"] }),
  });
  const q = quote.data;
  return (
    <>
      <details className="confirm">
        <summary className="small secondary">At maturity…</summary>
        <form
          className="confirm-box"
          onSubmit={(e) => {
            e.preventDefault();
            write.mutate({
              path: "certificate",
              body: choice ? { at_maturity: "pay_out", pay_out_to: choice } : { at_maturity: "renew" },
            });
          }}
        >
          <label>
            When it matures{" "}
            <select value={choice} onChange={(e) => setChoice(e.target.value)}>
              <option value="">Renew for another term</option>
              {deposits.map((r) => (
                <option key={r.id} value={r.account_ref}>
                  Pay out to {r.account_ref} ({r.product || r.kind})
                </option>
              ))}
            </select>
          </label>
          <button className="small" disabled={write.isPending}>
            Save
          </button>
        </form>
      </details>
      <details className="confirm" onToggle={(e) => setClosing(e.currentTarget.open)}>
        <summary className="small danger">Close early…</summary>
        <form
          className="confirm-box"
          onSubmit={(e) => {
            e.preventDefault();
            write.mutate({ path: "certificate/close", body: { pay_to: payTo } });
          }}
        >
          {quote.error ? (
            <span className="form-error">{said(quote.error)}</span>
          ) : !q ? (
            <span className="muted">Working out what it pays…</span>
          ) : (
            <span data-testid="cd-quote">
              Pays {q.payout} {q.currency}
              {q.penalty !== "0.00" ? ` after a penalty of ${q.penalty}` : ""}
              {q.accrued !== "0.00" ? ` (with ${q.accrued} interest to date)` : ""}.
              {q.penalty_free && ` ${q.penalty_free}: no penalty.`}
            </span>
          )}
          {deposits.length === 0 ? (
            <span className="muted">It needs an open checking or savings account to be paid into.</span>
          ) : (
            <>
              <label>
                Into{" "}
                <select value={payTo} onChange={(e) => setPayTo(e.target.value)} required>
                  {deposits.map((r) => (
                    <option key={r.id} value={r.account_ref}>
                      {r.account_ref} ({r.product || r.kind})
                    </option>
                  ))}
                </select>
              </label>
              <button className="small danger-solid" disabled={write.isPending || !q}>
                Yes, close it
              </button>
            </>
          )}
        </form>
      </details>
    </>
  );
}
