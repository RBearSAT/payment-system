import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// The instructions page of Funds Transfer (/money/transfers), Disbursements
// (/money/disbursements) and Bill Payment (/money/bill-payments): the list with status
// tabs, the new-instruction form, Cancel for a pending one, and a payee abroad's quote
// to confirm. From {base}/api/{slug}; the same pages as
// crates/common/templates/instructions.html and quote.html.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useLocation, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
/** Each app's page, by its base: which instructions its API path names. */
const SLUGS = {
    "/money/transfers": "transfers",
    "/money/disbursements": "disbursements",
    "/money/bill-payments": "bill-payments",
};
const STATUSES = ["", "pending", "submitted", "completed", "failed", "cancelled"];
const tabLabel = (s) => (s ? s[0].toUpperCase() + s.slice(1) : "All");
/** One per form: the same form sent twice (or confirmed twice) makes one instruction. */
function newKey() {
    if (globalThis.crypto?.randomUUID)
        return globalThis.crypto.randomUUID();
    return Array.from({ length: 32 }, () => Math.floor(Math.random() * 16).toString(16)).join("");
}
const blank = () => ({
    amount: "",
    currency: "USD",
    debtor_account: "",
    creditor_account: "",
    reference: "",
    idempotency_key: newKey(),
});
function said(e) {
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
        queryFn: () => api.get(status ? `${api_path}?status=${encodeURIComponent(status)}` : api_path),
    });
    const queries = useQueryClient();
    const [notice, setNotice] = useState(null);
    const [form, setForm] = useState(blank);
    const [problem, setProblem] = useState(null);
    const [quote, setQuote] = useState(null);
    // What a create or a confirm led to: made, a quote to confirm, or refused (the form
    // comes back with what was typed, and why).
    const answered = {
        onSuccess: (step) => {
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
        onError: (e) => {
            setQuote(null);
            setProblem(said(e));
        },
    };
    const create = useMutation({ mutationFn: () => api.post(api_path, form), ...answered });
    const confirm = useMutation({
        mutationFn: (q) => api.post(`${api_path}/confirm`, {
            quote_id: q.quote_id,
            amount_minor: q.amount_minor,
            currency: q.currency,
            debtor_account: q.debtor_account,
            creditor_account: q.creditor_account,
            reference: q.reference,
            idempotency_key: q.idempotency_key,
        }),
        ...answered,
    });
    const title = quote ? `Confirm ${data?.mixed ? "payment" : (data?.noun ?? "").toLowerCase()}` : (data?.plural ?? "");
    return (_jsx(Layout, { base: base, title: title || "…", children: error ? (_jsx(ErrorCard, { error: error, back: { href: "/", label: "the Bank" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : quote ? (_jsx(QuoteCard, { data: data, quote: quote.quote, notice: quote.notice, busy: confirm.isPending, onConfirm: () => confirm.mutate(quote.quote), onCancel: () => setQuote(null) })) : (_jsxs(_Fragment, { children: [_jsx("h1", { children: data.plural }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), _jsx(NewInstruction, { data: data, form: form, setForm: setForm, problem: problem, busy: create.isPending, onSubmit: () => {
                        setNotice(null);
                        create.mutate();
                    } }), _jsx("nav", { className: "tabs", "aria-label": "Filter by status", children: STATUSES.map((s) => (_jsx(Link, { to: s ? `?status=${s}` : ".", className: s === status ? "active" : undefined, "aria-current": s === status ? "page" : undefined, onClick: () => setNotice(null), children: tabLabel(s) }, s || "all"))) }), _jsx(Rows, { data: data, apiPath: api_path, base: base, say: setNotice })] })) }));
}
function NewInstruction({ data, form, setForm, problem, busy, onSubmit, }) {
    const [open, setOpen] = useState(false);
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        onSubmit();
    };
    const noun = data.noun.toLowerCase();
    return (_jsxs("details", { className: "card new-form", open: open || problem != null, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsxs("summary", { children: ["+ New ", noun] }), problem && _jsx("p", { className: "form-error", children: problem }), _jsxs("form", { onSubmit: submit, className: "form-grid", autoComplete: "off", children: [_jsxs("label", { children: ["Amount", _jsx("input", { value: form.amount, onChange: field("amount"), inputMode: "decimal", placeholder: "125.50", required: true })] }), _jsxs("label", { children: ["Currency", _jsx("input", { value: form.currency, onChange: field("currency"), maxLength: 3, pattern: "[A-Za-z]{3}", title: "3-letter code, e.g. USD", required: true, className: "upper" })] }), _jsxs("label", { className: "wide", children: [data.from_label, " ", _jsx("span", { className: "hint", children: "debtor" }), _jsxs("select", { value: form.debtor_account, onChange: field("debtor_account"), required: true, children: [_jsx("option", { value: "", children: "Choose an account\u2026" }), data.from_choices.map((c) => (_jsx("option", { value: c.account_ref, children: c.label }, c.account_ref)))] })] }), _jsxs("label", { className: "wide", children: [data.to_label, " ", _jsxs("span", { className: "hint", children: ["creditor", data.add_account && (_jsxs(_Fragment, { children: [" · ", _jsx("a", { href: data.add_account.href, children: data.add_account.label })] }))] }), _jsxs("select", { value: form.creditor_account, onChange: field("creditor_account"), required: true, children: [_jsx("option", { value: "", children: "Choose an account\u2026" }), data.to_choices.map((c) => (_jsx("option", { value: c.account_ref, children: c.label }, c.account_ref)))] })] }), _jsxs("label", { className: "wide", children: ["Reference ", _jsx("span", { className: "hint", children: "optional" }), _jsx("input", { value: form.reference, onChange: field("reference"), maxLength: 140, placeholder: data.reference_placeholder })] }), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: busy, children: busy ? "Creating…" : `Create ${noun}` }) }), _jsx("p", { className: "wide muted form-note", children: _jsx(Note, { text: data.form_note }) })] })] }));
}
/** A form note: plain text, where `[label](/path)` is a link to one of the Bank's own
 * paths. Drawn as text and links, never as HTML. */
export function Note({ text }) {
    const parts = [];
    const link = /\[([^\]]+)\]\((\/[^)\s]*)\)/g;
    let at = 0;
    for (const m of text.matchAll(link)) {
        const href = m[2];
        if (href.startsWith("//") || href.includes("\\"))
            continue;
        parts.push(text.slice(at, m.index), { label: m[1], href });
        at = m.index + m[0].length;
    }
    parts.push(text.slice(at));
    return (_jsx(_Fragment, { children: parts.map((p, i) => (typeof p === "string" ? p : _jsx("a", { href: p.href, children: p.label }, i))) }));
}
function Rows({ data, apiPath, base, say, }) {
    if (data.rows.length === 0) {
        return (_jsx("section", { className: "card flush", children: _jsx("p", { className: "empty muted", children: data.filter
                    ? `No ${data.filter} ${data.slug}.`
                    : `No ${data.slug} yet. Use "+ New ${data.noun.toLowerCase()}" above to create one.` }) }));
    }
    return (_jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "#" }), data.mixed && _jsx("th", { children: "Kind" }), _jsx("th", { children: "Created (UTC)" }), _jsx("th", { children: "From \u2192 To" }), _jsx("th", { children: "Reference" }), _jsx("th", { children: "Rail" }), _jsx("th", { className: "num", children: "Amount" }), _jsx("th", { children: "Status" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.rows.map((p) => (_jsx(Row, { p: p, mixed: data.mixed, apiPath: apiPath, base: base, say: say }, p.id))) })] }) }), data.rows.length >= data.limit && _jsxs("p", { className: "muted table-note", children: ["Showing the latest ", data.limit, "."] })] }));
}
function Row({ p, mixed, apiPath, base, say, }) {
    const queries = useQueryClient();
    const cancel = useMutation({
        mutationFn: () => api.post(`${apiPath}/${p.id}/cancel`, {}),
        onSuccess: (done) => say({ text: done.message, isError: false }),
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["instructions", base] }),
    });
    return (_jsxs("tr", { children: [_jsx("td", { className: "muted", children: p.id }), mixed && _jsx("td", { children: p.kind }), _jsxs("td", { className: "nowrap", children: [p.created, _jsxs("div", { className: "muted", children: ["by ", p.submitted_by] })] }), _jsxs("td", { children: [_jsxs("div", { children: [_jsx("code", { children: p.from.account_ref }), " ", p.from.detail && _jsx("span", { className: "muted", children: p.from.detail })] }), _jsxs("div", { children: ["\u2192 ", _jsx("code", { children: p.to.account_ref }), " ", p.to.detail && _jsx("span", { className: "muted", children: p.to.detail })] })] }), _jsx("td", { children: p.reference }), _jsxs("td", { className: "nowrap", children: [p.rail, p.batch && (_jsx("div", { className: "muted", children: _jsxs("a", { href: `/money/settlement/batches/${p.batch}`, children: ["batch #", p.batch] }) }))] }), _jsxs("td", { className: "num nowrap", children: [_jsx("strong", { children: p.amount }), " ", p.currency, p.fx_note && _jsx("div", { className: "muted fx-note", children: p.fx_note })] }), _jsxs("td", { children: [_jsx("span", { className: `status status-${p.status}`, children: p.status }), p.failure_reason && _jsx("div", { className: "muted failure-reason", children: p.failure_reason })] }), _jsx("td", { className: "row-actions", children: p.can_cancel ? (_jsx("button", { className: "small secondary", disabled: cancel.isPending, onClick: () => cancel.mutate(), children: "Cancel" })) : (
                // Its file has gone to the bank; the answer is recorded in the Settlement app.
                p.awaiting_bank && _jsx("span", { className: "muted", children: "Awaiting the bank" })) })] }));
}
function QuoteCard({ data, quote: q, notice, busy, onConfirm, onCancel, }) {
    const noun = data.mixed ? "payment" : data.noun.toLowerCase();
    return (_jsxs(_Fragment, { children: [_jsxs("h1", { children: ["Confirm ", noun, " abroad"] }), _jsx("p", { className: "muted", children: "Paid through the Bank's correspondent bank, at the rate below." }), notice && (_jsx("p", { className: "notice error", role: "status", children: notice })), _jsxs("section", { className: "card", children: [_jsxs("dl", { className: "quote", children: [_jsx("dt", { children: "From" }), _jsxs("dd", { children: [_jsx("code", { children: q.debtor_account }), " ", _jsx("span", { className: "muted", children: q.from })] }), _jsx("dt", { children: "To" }), _jsxs("dd", { children: [_jsx("code", { children: q.creditor_account }), " ", _jsx("span", { className: "muted", children: q.to })] }), _jsx("dt", { children: "You send" }), _jsxs("dd", { children: [q.send, " ", q.source_currency] }), _jsx("dt", { children: "Fee" }), _jsxs("dd", { children: [q.fee, " ", q.source_currency, " ", _jsxs("span", { className: "muted", children: ["(the Bank's flat fee for a ", q.rail_short, " payment)"] })] }), _jsx("dt", { children: "Total from your account" }), _jsxs("dd", { children: [_jsx("strong", { children: q.total }), " ", q.source_currency] }), _jsx("dt", { children: "They receive" }), _jsxs("dd", { children: [_jsx("strong", { children: q.receive }), " ", q.target_currency] }), _jsx("dt", { children: "Rate" }), _jsxs("dd", { children: ["1 ", q.source_currency, " = ", q.rate, " ", q.target_currency, " ", _jsxs("span", { className: "muted", children: ["(mid-market ", q.mid_rate, ", less the Bank's ", q.margin, ")"] })] }), _jsx("dt", { children: "Goes by" }), _jsx("dd", { children: q.rail }), q.reference && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Reference" }), _jsx("dd", { children: q.reference })] }))] }), _jsxs("p", { children: ["This rate holds until ", _jsxs("strong", { children: [q.expires, " UTC"] }), " (two minutes from the quote). After that, you'll be offered a new one."] }), _jsxs("div", { className: "inline-form", children: [_jsx("button", { onClick: onConfirm, disabled: busy, children: busy ? "Paying…" : "Confirm and pay" }), _jsx("button", { className: "secondary", onClick: onCancel, disabled: busy, children: "Cancel" })] })] })] }));
}
