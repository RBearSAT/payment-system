import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Account Management (/accounts): the Bank's own accounts (deposits and the credit cards
// it issues), the status tabs, an admin's open-account form and actions (freeze,
// close, cash deposit, card charge, give away), from /accounts/api/accounts. The same
// page as services/account-app/templates/accounts.html.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/accounts";
const API = `${BASE}/api/accounts`;
const STATUSES = [
    { label: "All", status: "" },
    { label: "Active", status: "active" },
    { label: "Frozen", status: "frozen" },
    { label: "Closed", status: "closed" },
];
const KINDS = [
    { kind: "deposit", label: "Deposit account" },
    { kind: "credit_card", label: "Credit card" },
];
function said(e) {
    return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}
export function Accounts() {
    const [params] = useSearchParams();
    const status = params.get("status") ?? "";
    const asked = params.get("new");
    const { data, error } = useQuery({
        queryKey: ["accounts", status],
        queryFn: () => api.get(status ? `${API}?status=${encodeURIComponent(status)}` : API),
    });
    const [notice, setNotice] = useState(null);
    return (_jsxs(Layout, { base: BASE, title: "Accounts", children: [_jsx("h1", { children: "Accounts" }), _jsxs("p", { className: "muted", children: [data?.admin ? "Everyone's" : "Your", " accounts with the Bank: deposit accounts and credit cards it issues.", data && !data.admin && " The Bank opens them for you.", " Accounts at other banks, which you move money to and from, are under ", _jsx("a", { href: "/accounts/external", children: "External accounts" }), "; bills are in", " ", _jsx("a", { href: "/money/bill-payments/bills", children: "Bill Payment" }), "."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), error ? (_jsx(ErrorCard, { error: error, back: { href: "/", label: "the Bank" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [data.admin && (_jsx(OpenForm, { data: data, initial: KINDS.some((k) => k.kind === asked) ? asked : null, say: setNotice })), _jsx("nav", { className: "tabs", "aria-label": "Filter by status", children: STATUSES.map((t) => (_jsx(Link, { to: t.status ? `?status=${t.status}` : ".", className: t.status === status ? "active" : undefined, "aria-current": t.status === status ? "page" : undefined, onClick: () => setNotice(null), children: t.label }, t.label))) }), _jsx(Rows, { data: data, say: setNotice })] }))] }));
}
const blank = (kind) => ({ kind, name: "", account_type: "checking", credit_limit: "", owner: "" });
function OpenForm({ data, initial, say }) {
    const queries = useQueryClient();
    const [open, setOpen] = useState(initial != null);
    const [form, setForm] = useState(blank(initial ?? "deposit"));
    const [problem, setProblem] = useState(null);
    const add = useMutation({
        mutationFn: () => api.post(API, form),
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
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        say(null);
        add.mutate();
    };
    const card = form.kind === "credit_card";
    return (_jsxs("details", { className: "card new-form", id: "open", open: open, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsx("summary", { children: "+ Open account" }), _jsx("nav", { className: "tabs kind-tabs", "aria-label": "Kind of account", children: KINDS.map((k) => (_jsx("a", { href: `${BASE}?new=${k.kind}#open`, className: k.kind === form.kind ? "active" : undefined, "aria-current": k.kind === form.kind ? "page" : undefined, onClick: (e) => {
                        e.preventDefault();
                        setProblem(null);
                        setForm((f) => ({ ...f, kind: k.kind }));
                    }, children: k.label }, k.kind))) }), problem && _jsx("p", { className: "form-error", children: problem }), _jsxs("form", { onSubmit: submit, className: "form-grid accounts-form", autoComplete: "off", children: [_jsxs("label", { children: ["Holder name", _jsx("input", { value: form.name, onChange: field("name"), maxLength: 100, placeholder: "e.g. Jane Doe", required: true })] }), card ? (_jsxs("label", { children: ["Credit limit ", _jsx("span", { className: "hint", children: data.currency }), _jsx("input", { value: form.credit_limit, onChange: field("credit_limit"), inputMode: "decimal", maxLength: 20, placeholder: "e.g. 5,000.00", required: true })] })) : (_jsxs("label", { children: ["Account type", _jsxs("select", { value: form.account_type, onChange: field("account_type"), children: [_jsx("option", { value: "checking", children: "Checking" }), _jsx("option", { value: "savings", children: "Savings" })] })] })), _jsxs("label", { children: ["Currency ", _jsx("span", { className: "fixed-value", children: data.currency })] }), data.admin && (_jsxs("label", { children: ["Owner ", _jsx("span", { className: "hint", children: "blank: yours" }), _jsx("input", { value: form.owner, onChange: field("owner"), maxLength: 64, placeholder: "an Identity user name", autoCapitalize: "off", spellCheck: false })] })), _jsxs("p", { className: "wide muted sensitive-note", children: ["The Bank issues the ", card ? "card number and expiry" : "account number", " and encrypts it at once: from then on it's only shown as Xs and its last 4 digits."] }), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: add.isPending, children: add.isPending ? "Opening…" : "Open account" }) })] })] }));
}
function Rows({ data, say }) {
    if (data.rows.length === 0) {
        return (_jsx("section", { className: "card flush", children: _jsx("p", { className: "empty muted", children: data.filter
                    ? `No ${data.filter} accounts.`
                    : data.admin
                        ? 'No accounts yet. Use "+ Open account" above to open one.'
                        : "No accounts yet: the Bank opens them for you." }) }));
    }
    return (_jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Reference" }), _jsx("th", { children: "Holder" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Details" }), _jsx("th", { children: "Number" }), _jsx("th", { children: "Limit" }), _jsx("th", { className: "num", children: "Balance" }), _jsx("th", { children: "Currency" }), _jsx("th", { children: "Opened" }), data.admin && _jsx("th", { children: "Owner" }), _jsx("th", { children: "Status" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.rows.map((a) => (_jsx(AccountRow, { a: a, admin: data.admin, say: say }, a.id))) })] }) }), data.rows.length >= data.limit && _jsxs("p", { className: "muted table-note", children: ["Showing the latest ", data.limit, "."] })] }));
}
function AccountRow({ a, admin, say }) {
    const queries = useQueryClient();
    const [owner, setOwner] = useState("");
    const [amount, setAmount] = useState("");
    const [text, setText] = useState("");
    const write = useMutation({
        mutationFn: (w) => api.post(`${API}/${a.id}/${w.path}`, w.body),
        onSuccess: (done) => {
            say({ text: done.message, isError: false });
            setOwner("");
            setAmount("");
            setText("");
        },
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["accounts"] }),
    });
    const status = (next) => write.mutate({ path: "status", body: { status: next } });
    const post = (e) => {
        e.preventDefault();
        write.mutate({ path: a.is_card ? "charge" : "deposit", body: { amount, text } });
    };
    return (_jsxs(_Fragment, { children: [a.head && (_jsx("tr", { className: "owner-group", children: _jsxs("th", { colSpan: admin ? 12 : 11, scope: "rowgroup", children: [a.head.owner, " ", _jsxs("span", { className: "muted", children: ["\u00B7 ", a.head.count, a.head.totals && ` · ${a.head.totals}`] })] }) })), _jsxs("tr", { children: [_jsx("td", { children: _jsx(Link, { to: `${BASE}/accounts/${a.id}`, children: _jsx("code", { children: a.account_ref }) }) }), _jsx("td", { children: a.name }), _jsx("td", { children: a.kind }), _jsx("td", { className: "nowrap", children: a.detail && (_jsxs(_Fragment, { children: [_jsx("span", { className: "muted", children: a.detail_label }), " ", _jsx("code", { children: a.detail })] })) }), _jsx("td", { children: _jsx("span", { className: "masked", children: a.number }) }), _jsx("td", { className: "nowrap", children: a.limit }), _jsxs("td", { className: "num nowrap", children: [a.is_card && _jsx("span", { className: "muted", children: "owed " }), a.balance, a.available && (_jsxs(_Fragment, { children: [_jsx("br", {}), _jsxs("span", { className: "muted", children: ["available ", a.available] })] }))] }), _jsx("td", { children: a.currency }), _jsx("td", { className: "nowrap", children: a.opened }), admin && _jsx("td", { children: a.owner }), _jsx("td", { children: _jsx("span", { className: `status status-${a.status}`, children: a.status }) }), _jsxs("td", { className: "row-actions", children: [(a.can_freeze || a.can_unfreeze || a.can_close) && (_jsxs("div", { children: [a.can_freeze && (_jsx("button", { className: "small secondary", disabled: write.isPending, onClick: () => status("frozen"), children: "Freeze" })), a.can_unfreeze && (_jsx("button", { className: "small", disabled: write.isPending, onClick: () => status("active"), children: "Unfreeze" })), a.can_close && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small danger", children: "Close\u2026" }), _jsxs("div", { className: "confirm-box", children: [_jsxs("span", { children: ["Close ", _jsx("code", { children: a.account_ref }), " for good?"] }), _jsx("button", { className: "small danger-solid", disabled: write.isPending, onClick: () => status("closed"), children: "Yes, close" })] })] }))] })), admin && a.status === "active" && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small secondary", children: a.is_card ? "Charge…" : "Deposit…" }), _jsxs("form", { className: "confirm-box", onSubmit: post, children: [_jsxs("label", { children: [a.is_card ? "Amount" : "Cash", " ", _jsx("input", { value: amount, onChange: (e) => setAmount(e.target.value), inputMode: "decimal", maxLength: 20, required: true, placeholder: a.is_card ? "e.g. 42.50" : "e.g. 500.00" })] }), _jsxs("label", { children: [a.is_card ? "Merchant" : "Memo", " ", _jsx("input", { value: text, onChange: (e) => setText(e.target.value), maxLength: 100, required: a.is_card, placeholder: a.is_card ? "e.g. Corner Grocery" : "optional" })] }), _jsx("button", { className: "small", disabled: write.isPending, children: a.is_card ? "Post charge" : "Deposit" })] })] })), admin && a.status !== "closed" && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small secondary", children: "Give to\u2026" }), _jsxs("form", { className: "confirm-box", onSubmit: (e) => {
                                            e.preventDefault();
                                            write.mutate({ path: "owner", body: { owner } });
                                        }, children: [_jsxs("label", { children: ["New owner", " ", _jsx("input", { value: owner, onChange: (e) => setOwner(e.target.value), maxLength: 64, required: true, autoCapitalize: "off", spellCheck: false, placeholder: "user name" })] }), _jsx("button", { className: "small", disabled: write.isPending, children: "Give" })] })] }))] })] })] }));
}
