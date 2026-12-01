import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Billers (/money/bill-payments/billers): the directory: search it, add a biller, a
// user's own billers waiting for review, and an admin's whole directory with its tabs
// and actions (clear for electronic payment, merge, edit), from
// /money/bill-payments/api. The same page as
// services/bill-payment-app/templates/billers.html (that app is now part of instruction-app).
//
// A biller's account number is sent once and never shown again (only masked).
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/money/bill-payments";
const API = `${BASE}/api`;
const TABS = [
    { label: "All", status: "" },
    { label: "Waiting for review", status: "review" },
    { label: "Active", status: "active" },
    { label: "Retired", status: "retired" },
];
function said(e) {
    return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}
/** A write to the directory: then it's shown as it now is, and what happened is said. */
function useWrite(say, done) {
    const queries = useQueryClient();
    return useMutation({
        mutationFn: (w) => api.post(`${API}/${w.path}`, w.body),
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
    const [notice, setNotice] = useState(null);
    const dir = useQuery({
        queryKey: ["directory", q, status],
        queryFn: () => api.get(`${API}/directory?q=${encodeURIComponent(q)}&status=${encodeURIComponent(status)}`),
    });
    const { data, error } = dir;
    // A search the Broker refused (too short, say) is said on the page, not as an error card.
    const searchError = error instanceof ApiFailure && error.status === 400 && q !== "" ? error.message : null;
    return (_jsxs(Layout, { base: BASE, title: "Billers", children: [_jsx("h1", { children: "Billers" }), _jsxs("p", { className: "muted", children: ["The directory of companies people pay bills to. The billers in it are paid electronically (ACH) and shared by everyone. A biller you add yourself has only a mailing address: it's paid by check, and only you can find it, until the Bank reviews it and adds its bank details; then it's paid electronically and shared. Add your own account with one on the ", _jsx("a", { href: `${BASE}/bills`, children: "My bills" }), " tab."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), _jsxs("form", { className: "card form-grid accounts-form", role: "search", onSubmit: (e) => {
                    e.preventDefault();
                    setNotice(null);
                    setParams(typed.trim() ? { q: typed.trim() } : {});
                }, children: [_jsxs("label", { className: "wide", children: ["Search ", _jsx("span", { className: "hint", children: "at least 2 characters of a biller's name" }), _jsx("input", { value: typed, onChange: (e) => setTyped(e.target.value), maxLength: 60, placeholder: "e.g. Water", minLength: 2, required: !data?.admin })] }), _jsxs("div", { className: "wide", children: [_jsx("button", { type: "submit", children: "Search" }), q !== "" && data?.admin && (_jsxs(_Fragment, { children: [" ", _jsx(Link, { to: ".", onClick: () => setTyped(""), children: "Show all" })] }))] })] }), searchError && (_jsx("p", { className: "notice error", role: "status", children: searchError })), error && !searchError ? (_jsx(ErrorCard, { error: error, back: { href: BASE, label: "Bill Payment" } })) : !data ? (!searchError && _jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsx(AddBiller, { d: data, say: setNotice }), data.mine.length > 0 && _jsx(Mine, { rows: data.mine }), data.admin && !data.searched && (_jsx("nav", { className: "tabs", "aria-label": "Filter by status", children: TABS.map((t) => (_jsx(Link, { to: t.status ? `?status=${t.status}` : ".", className: t.status === status ? "active" : undefined, "aria-current": t.status === status ? "page" : undefined, onClick: () => setNotice(null), children: t.label }, t.label))) })), (data.searched || data.admin) && _jsx(Rows, { d: data, say: setNotice })] }))] }));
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
function AddBiller({ d, say }) {
    const [open, setOpen] = useState(typeof window !== "undefined" && window.location.hash === "#add");
    const [form, setForm] = useState(empty);
    const [problem, setProblem] = useState(null);
    const queries = useQueryClient();
    const add = useMutation({
        mutationFn: () => api.post(`${API}/billers`, form),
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
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        say(null);
        add.mutate();
    };
    return (_jsxs("details", { className: "card new-form", id: "add", open: open, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsx("summary", { children: "+ Add a biller" }), problem && _jsx("p", { className: "form-error", children: problem }), _jsxs("form", { onSubmit: submit, className: "form-grid accounts-form", autoComplete: "off", children: [_jsxs("label", { children: ["Name", _jsx("input", { value: form.name, onChange: field("name"), maxLength: 60, placeholder: "e.g. Clearwater Utilities", required: true })] }), _jsxs("label", { children: ["Kind", _jsx(Select, { value: form.category, onChange: field("category"), choices: d.categories, required: true })] }), _jsx(Address, { form: form, field: field }), d.admin ? (_jsxs("fieldset", { className: "wide", children: [_jsxs("legend", { children: ["Bank details ", _jsx("span", { className: "hint", children: "optional: with them it's paid by ACH" })] }), _jsx(Bank, { form: form, field: field, types: d.account_types })] })) : (_jsx("p", { className: "wide muted", children: "It's added for you only, paid by check. Once the Bank has reviewed it and added its bank details, it's paid electronically and everyone can find it." })), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: add.isPending, children: add.isPending ? "Adding…" : "Add biller" }) })] })] }));
}
function Address({ form, field, wide = true }) {
    return (_jsxs(_Fragment, { children: [_jsxs("label", { className: wide ? "wide" : undefined, children: ["Street address ", wide && _jsx("span", { className: "hint", children: "where its payments are mailed" }), _jsx("input", { value: form.line1, onChange: field("line1"), maxLength: 60, placeholder: wide ? "e.g. PO Box 2200" : undefined, required: true })] }), _jsxs("label", { className: wide ? "wide" : undefined, children: ["Address line 2 ", wide && _jsx("span", { className: "hint", children: "optional" }), _jsx("input", { value: form.line2, onChange: field("line2"), maxLength: 60 })] }), _jsxs("label", { children: ["City ", _jsx("input", { value: form.city, onChange: field("city"), maxLength: 40, required: true })] }), _jsxs("label", { children: ["State", " ", _jsx("input", { value: form.state, onChange: field("state"), maxLength: 2, placeholder: wide ? "CA" : undefined, required: true, className: "upper" })] }), _jsxs("label", { children: ["ZIP code", " ", _jsx("input", { value: form.postal_code, onChange: field("postal_code"), maxLength: 10, placeholder: wide ? "94105" : undefined, required: true, inputMode: "numeric" })] })] }));
}
function Bank({ form, field, types, required = false, routingLabel = "Routing number", routingHint, }) {
    return (_jsxs(_Fragment, { children: [_jsxs("label", { children: [routingLabel, " ", routingHint && _jsx("span", { className: "hint", children: routingHint }), _jsx("input", { value: form.routing_number, onChange: field("routing_number"), maxLength: 9, inputMode: "numeric", required: required })] }), _jsxs("label", { children: ["Account number", " ", _jsx("input", { value: form.account_number, onChange: field("account_number"), maxLength: 17, inputMode: "numeric", autoComplete: "off", required: required })] }), _jsxs("label", { children: ["Account type ", _jsx(Select, { value: form.account_type, onChange: field("account_type"), choices: types, required: required })] })] }));
}
function Select({ value, onChange, choices, required, choose = true, }) {
    return (_jsxs("select", { value: value, onChange: onChange, required: required, children: [choose && _jsx("option", { value: "", children: "Choose\u2026" }), choices.map((c) => (_jsx("option", { value: c.value, children: c.label }, c.value)))] }));
}
function Mine({ rows }) {
    return (_jsxs(_Fragment, { children: [_jsx("h2", { className: "hub-section", children: "Your billers waiting for review" }), _jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Biller" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Address" }), _jsx("th", { children: "Paid" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: rows.map((b) => (_jsxs("tr", { children: [_jsx("td", { children: b.name }), _jsx("td", { children: b.category }), _jsx("td", { children: b.address }), _jsx("td", { className: "nowrap", children: b.paid_by }), _jsx("td", { className: "row-actions", children: _jsx(AddABill, { id: b.id }) })] }, b.id))) })] }) }), _jsx("p", { className: "muted table-note", children: "Only you can find these. The Bank reviews each one, adds its bank details and shares it with everyone." })] })] }));
}
function AddABill({ id }) {
    return (_jsx(Link, { className: "button small secondary", to: `${BASE}/bills?biller=${id}#open`, children: "Add a bill" }));
}
function Rows({ d, say }) {
    if (d.rows.length === 0) {
        return (_jsx("section", { className: "card flush", children: _jsx("p", { className: "empty muted", children: d.searched
                    ? `No biller's name contains "${d.q}".`
                    : d.reviewing
                        ? "No billers are waiting for review."
                        : "No billers." }) }));
    }
    return (_jsx("section", { className: "card flush", children: _jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Biller" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Address" }), _jsx("th", { children: "Paid" }), d.admin && (_jsxs(_Fragment, { children: [_jsx("th", { children: "Bank details" }), _jsx("th", { children: "#" }), _jsx("th", { children: "Added by" }), _jsx("th", { children: "Status" })] })), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: d.rows.map((b) => (_jsx(BillerRow, { b: b, d: d, say: say }, b.id))) })] }) }) }));
}
function BillerRow({ b, d, say }) {
    return (_jsxs("tr", { children: [_jsx("td", { children: b.name }), _jsx("td", { children: b.category }), _jsx("td", { children: b.address }), _jsx("td", { className: "nowrap", children: b.paid_by }), d.admin && (_jsxs(_Fragment, { children: [_jsx("td", { className: "nowrap", children: b.electronic ? _jsx("span", { className: "masked", children: b.bank }) : _jsx("span", { className: "muted", children: "none" }) }), _jsx("td", { className: "muted", children: b.id }), _jsxs("td", { children: [b.added_by ? b.added_by : _jsx("span", { className: "muted", children: "shared" }), b.duplicate_of && _jsxs("div", { className: "muted", children: ["likely a copy of biller ", b.duplicate_of] })] }), _jsx("td", { children: b.retired ? (_jsx("span", { className: "status status-closed", children: "retired" })) : (_jsx("span", { className: "status status-active", children: "active" })) })] })), _jsxs("td", { className: "row-actions", children: [!b.retired && _jsx(AddABill, { id: b.id }), d.admin && !b.retired && !b.electronic && (_jsxs(_Fragment, { children: [_jsx(Clear, { b: b, d: d, say: say }), _jsx(MergeInto, { b: b, say: say })] })), d.admin && _jsx(Edit, { b: b, d: d, say: say })] })] }));
}
/** One of a row's actions: a summary that opens a small form. */
function Action({ label, className, open, children, }) {
    return (_jsxs("details", { className: "confirm", open: open, children: [_jsx("summary", { className: className, children: label }), children] }));
}
function Clear({ b, d, say }) {
    const [form, setForm] = useState(empty);
    const write = useWrite(say, () => setForm(empty));
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    return (_jsx(Action, { label: "Clear for electronic payment\u2026", className: "small", open: d.reviewing && b.duplicate_of == null, children: _jsxs("form", { className: "confirm-box form-grid", autoComplete: "off", onSubmit: (e) => {
                e.preventDefault();
                write.mutate({ path: `billers/${b.id}/clear`, body: form });
            }, children: [_jsx(Bank, { form: form, field: field, types: d.account_types, required: true }), _jsx("button", { className: "small", disabled: write.isPending, children: "Clear and share" }), _jsxs("p", { className: "muted", children: ["It's paid by ACH from now on, everyone can find it, and it no longer belongs to ", b.added_by, "."] })] }) }));
}
function MergeInto({ b, say }) {
    const [into, setInto] = useState(b.duplicate_of ?? "");
    const write = useWrite(say);
    return (_jsx(Action, { label: "Merge into\u2026", className: "small secondary", open: b.duplicate_of != null, children: _jsxs("form", { className: "confirm-box", onSubmit: (e) => {
                e.preventDefault();
                write.mutate({ path: `billers/${b.id}/merge`, body: { into } });
            }, children: [_jsxs("label", { children: ["Shared biller # ", _jsx("input", { value: into, onChange: (e) => setInto(e.target.value), inputMode: "numeric", required: true })] }), _jsx("button", { className: "small", disabled: write.isPending, children: "Merge" }), _jsx("span", { className: "muted", children: "Its bills move there; it's retired." })] }) }));
}
function Edit({ b, d, say }) {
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
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    return (_jsx(Action, { label: "Edit\u2026", className: "small secondary", children: _jsxs("form", { className: "confirm-box form-grid", autoComplete: "off", onSubmit: (e) => {
                e.preventDefault();
                write.mutate({ path: `billers/${b.id}`, body: { ...form, status } });
            }, children: [_jsxs("label", { children: ["Name ", _jsx("input", { value: form.name, onChange: field("name"), maxLength: 60, required: true })] }), _jsxs("label", { children: ["Kind ", _jsx(Select, { value: form.category, onChange: field("category"), choices: d.categories, choose: false })] }), _jsx(Address, { form: form, field: field, wide: false }), _jsx(Bank, { form: form, field: field, types: d.account_types, routingLabel: b.electronic ? "New routing number" : "Routing number", routingHint: b.electronic ? "blank: keep" : "to pay by ACH" }), _jsxs("label", { children: ["Status", _jsxs("select", { value: status, onChange: (e) => setStatus(e.target.value), children: [_jsx("option", { value: "active", children: "Active" }), _jsx("option", { value: "retired", children: "Retired: no new bills or payments" })] })] }), _jsx("button", { className: "small", disabled: write.isPending, children: "Save" })] }) }));
}
