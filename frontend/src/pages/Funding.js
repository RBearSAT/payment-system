import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// External accounts (/accounts/external): the funding accounts at other banks, the status
// tabs, the add-account form and an admin's actions, from /accounts/external/api/accounts.
// The same page as services/external-account-app/templates/funding.html.
//
// The account number or IBAN is sent once and never shown again: after a refused add
// it's cleared, as the askama page does, and the list only has masked numbers.
import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/accounts/external";
const API = `${BASE}/api/accounts`;
const BILL_PAYMENT = "/money/bill-payments";
const KINDS = [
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
/** What a failed write says. */
function said(e) {
    return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}
export function Funding() {
    const [params] = useSearchParams();
    const status = params.get("status") ?? "";
    const asked = params.get("new");
    // Cards used to be added here (old links): a card is a bill now.
    useEffect(() => {
        if (asked === "card")
            window.location.replace(`${BILL_PAYMENT}/bills?add=1#open`);
    }, [asked]);
    const list = useQuery({
        queryKey: ["funding", status],
        queryFn: () => api.get(status ? `${API}?status=${encodeURIComponent(status)}` : API),
    });
    const [notice, setNotice] = useState(null);
    const { data, error } = list;
    return (_jsxs(Layout, { base: BASE, title: "Funding accounts", children: [_jsx("h1", { children: "Funding accounts" }), _jsxs("p", { className: "muted", children: [data?.admin ? "Everyone's accounts" : "Your accounts", " at other banks that the Bank's own accounts pay and are paid by, in ", _jsx("a", { href: "/money/transfers", children: "Funds Transfer" }), ". The Bank's own accounts are in", " ", _jsx("a", { href: "/accounts", children: "Account Management" }), ". They're only for moving money in and out: bills, and cards issued elsewhere, are added in ", _jsx("a", { href: `${BILL_PAYMENT}/bills`, children: "Bill Payment" }), " and paid from your accounts at this Bank."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), error ? (_jsx(ErrorCard, { error: error, back: { href: "/accounts", label: "Account Management" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsx(AddForm, { data: data, initial: KINDS.some((k) => k.kind === asked) ? asked : null, onDone: setNotice }), _jsx("nav", { className: "tabs", "aria-label": "Filter by status", children: STATUSES.map((t) => (_jsx(Link, { to: t.status ? `?status=${t.status}` : ".", className: t.status === status ? "active" : undefined, "aria-current": t.status === status ? "page" : undefined, onClick: () => setNotice(null), children: t.label }, t.label))) }), _jsx(Rows, { data: data, onDone: setNotice })] }))] }));
}
const blank = (kind) => ({
    kind,
    name: "",
    currency: KINDS.find((k) => k.kind === kind).currency ?? "CAD",
    routing_number: "",
    account_type: "checking",
    sort_code: "",
    bic: "",
    country: "",
    account_number: "",
    iban: "",
    owner: "",
});
function AddForm({ data, initial, onDone, }) {
    const queries = useQueryClient();
    const [open, setOpen] = useState(initial != null);
    const [form, setForm] = useState(blank(initial ?? "us_bank"));
    const [problem, setProblem] = useState(null);
    const kind = KINDS.find((k) => k.kind === form.kind);
    const add = useMutation({
        mutationFn: () => api.post(API, { ...form, currency: kind.currency ?? form.currency }),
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
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        onDone(null);
        add.mutate();
    };
    return (_jsxs("details", { className: "card new-form", id: "open", open: open, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsx("summary", { children: "+ Add account" }), _jsx("nav", { className: "tabs kind-tabs", "aria-label": "Kind of account", children: KINDS.map((k) => (_jsx("a", { href: `${BASE}?new=${k.kind}#open`, className: k.kind === form.kind ? "active" : undefined, "aria-current": k.kind === form.kind ? "page" : undefined, onClick: (e) => {
                        e.preventDefault();
                        setProblem(null);
                        setForm((f) => ({ ...blank(k.kind), name: f.name, owner: f.owner }));
                    }, children: k.label }, k.kind))) }), problem && _jsx("p", { className: "form-error", children: problem }), _jsxs("form", { onSubmit: submit, className: "form-grid accounts-form", autoComplete: "off", children: [_jsxs("label", { children: ["Holder name", _jsx("input", { value: form.name, onChange: field("name"), maxLength: 100, placeholder: "e.g. Jane Doe", required: true })] }), form.kind === "us_bank" && (_jsxs(_Fragment, { children: [_jsxs("label", { children: ["Routing number ", _jsx("span", { className: "hint", children: "9 digits" }), _jsx("input", { value: form.routing_number, onChange: field("routing_number"), inputMode: "numeric", maxLength: 11, pattern: "\\s*[0-9]{9}\\s*", title: "9 digits", placeholder: "e.g. 021000021", required: true })] }), _jsx(Number, { label: kind.number, hint: "4\u201317 digits", value: form.account_number, onChange: field("account_number"), max: 25, numeric: true, placeholder: "e.g. 123456789" }), _jsxs("label", { children: ["Account type", _jsxs("select", { value: form.account_type, onChange: field("account_type"), children: [_jsx("option", { value: "checking", children: "Checking" }), _jsx("option", { value: "savings", children: "Savings" })] })] })] })), form.kind === "uk_bank" && (_jsxs(_Fragment, { children: [_jsxs("label", { children: ["Sort code ", _jsx("span", { className: "hint", children: "6 digits" }), _jsx("input", { value: form.sort_code, onChange: field("sort_code"), inputMode: "numeric", maxLength: 8, placeholder: "e.g. 12-34-56", required: true })] }), _jsx(Number, { label: kind.number, hint: "8 digits", value: form.account_number, onChange: field("account_number"), max: 12, numeric: true, placeholder: "e.g. 31415926" })] })), form.kind === "eu_bank" && (_jsxs(_Fragment, { children: [_jsx(Number, { label: kind.number, hint: "SEPA country", value: form.iban, onChange: field("iban"), max: 42, upper: true, placeholder: "e.g. DE89 3704 0044 0532 0130 00" }), _jsxs("label", { children: ["BIC ", _jsx("span", { className: "hint", children: "optional" }), _jsx("input", { value: form.bic, onChange: field("bic"), maxLength: 11, placeholder: "e.g. COBADEFFXXX", className: "upper" })] })] })), form.kind === "other_bank" && (_jsxs(_Fragment, { children: [_jsxs("label", { children: ["Country ", _jsx("span", { className: "hint", children: "2 letters, not US, UK or SEPA" }), _jsx("input", { value: form.country, onChange: field("country"), maxLength: 2, pattern: "[A-Za-z]{2}", title: "2-letter country code, e.g. CA", placeholder: "e.g. CA", required: true, className: "upper" })] }), _jsxs("label", { children: ["BIC ", _jsx("span", { className: "hint", children: "of the bank, in that country" }), _jsx("input", { value: form.bic, onChange: field("bic"), maxLength: 11, placeholder: "e.g. ROYCCAT2XXX", required: true, className: "upper" })] }), _jsx(Number, { label: kind.number, hint: "4\u201334 letters or digits", value: form.account_number, onChange: field("account_number"), max: 40, upper: true, placeholder: "e.g. 0012345678" })] })), kind.currency ? (_jsxs("label", { children: ["Currency ", _jsx("span", { className: "fixed-value", children: kind.currency })] })) : (_jsxs("label", { children: ["Currency ", _jsx("span", { className: "hint", children: "paid by wire" }), _jsx("select", { value: form.currency, onChange: field("currency"), children: data.wire_currencies.map((c) => (_jsx("option", { value: c, children: c }, c))) })] })), _jsxs("p", { className: "wide muted sensitive-note", children: ["The ", kind.number.toLowerCase(), " is encrypted as soon as it reaches the Broker and from then on only shown as Xs and its last 4 characters. It's only decrypted to write the transaction files sent to the banks.", problem && " For your safety it isn't filled in again: please re-type it."] }), data.admin && (_jsxs("label", { children: ["Owner ", _jsx("span", { className: "hint", children: "blank: yours" }), _jsx("input", { value: form.owner, onChange: field("owner"), maxLength: 64, placeholder: "an Identity user name", autoCapitalize: "off", spellCheck: false })] })), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: add.isPending, children: add.isPending ? "Adding…" : "Add account" }) })] })] }));
}
/** The account number or IBAN: never filled in by the browser, nor kept after a refusal. */
function Number(props) {
    return (_jsxs("label", { children: [props.label, " ", _jsx("span", { className: "hint", children: props.hint }), _jsx("input", { value: props.value, onChange: props.onChange, inputMode: props.numeric ? "numeric" : undefined, maxLength: props.max, placeholder: props.placeholder, required: true, autoComplete: "off", className: props.upper ? "upper" : undefined })] }));
}
function Rows({ data, onDone }) {
    if (data.rows.length === 0) {
        return (_jsx("section", { className: "card flush", children: _jsx("p", { className: "empty muted", children: data.filter ? `No ${data.filter} accounts.` : 'No funding accounts yet. Use "+ Add account" above to add one.' }) }));
    }
    const columns = data.admin ? 10 : 9;
    return (_jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Reference" }), _jsx("th", { children: "Holder" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Bank code" }), _jsx("th", { children: "Number" }), _jsx("th", { children: "Currency" }), _jsx("th", { children: "Opened" }), data.admin && _jsx("th", { children: "Owner" }), _jsx("th", { children: "Status" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.rows.map((a) => (_jsx(AccountRow, { a: a, admin: data.admin, columns: columns, onDone: onDone }, a.id))) })] }) }), data.rows.length >= data.limit && _jsxs("p", { className: "muted table-note", children: ["Showing the latest ", data.limit, "."] })] }));
}
function AccountRow({ a, admin, columns, onDone, }) {
    const queries = useQueryClient();
    const [owner, setOwner] = useState("");
    const write = useMutation({
        mutationFn: (w) => api.post(`${API}/${a.id}/${w.path}`, w.body),
        onSuccess: (done) => {
            onDone({ text: done.message, isError: false });
            setOwner("");
        },
        onError: (e) => onDone({ text: said(e), isError: true }),
        // Either way the list is shown as it now is.
        onSettled: () => void queries.invalidateQueries({ queryKey: ["funding"] }),
    });
    const status = (next) => write.mutate({ path: "status", body: { status: next } });
    return (_jsxs(_Fragment, { children: [a.head && (_jsx("tr", { className: "owner-group", children: _jsxs("th", { colSpan: columns, scope: "rowgroup", children: [a.head.owner, " ", _jsxs("span", { className: "muted", children: ["\u00B7 ", a.head.count, a.head.totals && ` · ${a.head.totals}`] })] }) })), _jsxs("tr", { children: [_jsx("td", { children: _jsx("code", { children: a.account_ref }) }), _jsx("td", { children: a.name }), _jsx("td", { children: a.kind }), _jsx("td", { className: "nowrap", children: a.bank_code && (_jsxs(_Fragment, { children: [_jsx("span", { className: "muted", children: a.bank_code_label }), " ", _jsx("code", { children: a.bank_code })] })) }), _jsx("td", { children: _jsx("span", { className: "masked", children: a.number }) }), _jsx("td", { children: a.currency }), _jsx("td", { className: "nowrap", children: a.opened }), admin && _jsx("td", { children: a.owner }), _jsx("td", { children: _jsx("span", { className: `status status-${a.status}`, children: a.status }) }), _jsxs("td", { className: "row-actions", children: [(a.can_freeze || a.can_unfreeze || a.can_close) && (_jsxs("div", { children: [a.can_freeze && (_jsx("button", { className: "small secondary", disabled: write.isPending, onClick: () => status("frozen"), children: "Freeze" })), a.can_unfreeze && (_jsx("button", { className: "small", disabled: write.isPending, onClick: () => status("active"), children: "Unfreeze" })), a.can_close && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small danger", children: "Close\u2026" }), _jsxs("div", { className: "confirm-box", children: [_jsxs("span", { children: ["Close ", _jsx("code", { children: a.account_ref }), " for good?"] }), _jsx("button", { className: "small danger-solid", disabled: write.isPending, onClick: () => status("closed"), children: "Yes, close" })] })] }))] })), admin && a.status !== "closed" && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small secondary", children: "Give to\u2026" }), _jsxs("form", { className: "confirm-box", onSubmit: (e) => {
                                            e.preventDefault();
                                            write.mutate({ path: "owner", body: { owner } });
                                        }, children: [_jsxs("label", { children: ["New owner", " ", _jsx("input", { value: owner, onChange: (e) => setOwner(e.target.value), maxLength: 64, required: true, autoCapitalize: "off", spellCheck: false, placeholder: "user name" })] }), _jsx("button", { className: "small", disabled: write.isPending, children: "Give" })] })] }))] })] })] }));
}
