import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// My bills (/money/bill-payments/bills): the bills, the status tabs, the add-bill form
// (search the directory, choose a biller, then the account number with it) and an
// admin's actions, from /money/bill-payments/api. The same page as
// services/bill-payment-app/templates/bills.html (that app is now part of instruction-app).
//
// The customer number is sent once and never shown again: after a refused add it's
// cleared, as the askama page does, and the list only has masked numbers.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/money/bill-payments";
const API = `${BASE}/api`;
const STATUSES = [
    { label: "All", status: "" },
    { label: "Active", status: "active" },
    { label: "Frozen", status: "frozen" },
    { label: "Closed", status: "closed" },
];
function said(e) {
    return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}
export function Bills() {
    const [params, setParams] = useSearchParams();
    const status = params.get("status") ?? "";
    const list = useQuery({
        queryKey: ["bills", status],
        queryFn: () => api.get(status ? `${API}/bills?status=${encodeURIComponent(status)}` : `${API}/bills`),
    });
    const [notice, setNotice] = useState(null);
    const { data, error } = list;
    return (_jsxs(Layout, { base: BASE, title: "My bills", children: [_jsx("h1", { children: data?.admin ? "Bills" : "My bills" }), _jsxs("p", { className: "muted", children: [data?.admin ? "Everyone's" : "Your", " accounts with billers, paid from your accounts at this Bank on", " ", _jsx("a", { href: BASE, children: "Pay a bill" }), ". A biller with bank details is paid electronically (ACH); one with only a mailing address, by check."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), error ? (_jsx(ErrorCard, { error: error, back: { href: BASE, label: "Bill Payment" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsx(AddBill, { admin: data.admin, params: params, choose: (id) => setParams((p) => {
                            const next = new URLSearchParams(p);
                            next.delete("q");
                            if (id)
                                next.set("biller", id);
                            else
                                next.delete("biller");
                            return next;
                        }), search: (q) => setParams((p) => {
                            const next = new URLSearchParams(p);
                            next.delete("biller");
                            next.set("q", q);
                            return next;
                        }), onDone: setNotice }), _jsx("nav", { className: "tabs", "aria-label": "Filter by status", children: STATUSES.map((t) => (_jsx(Link, { to: t.status ? `?status=${t.status}` : ".", className: t.status === status ? "active" : undefined, "aria-current": t.status === status ? "page" : undefined, onClick: () => setNotice(null), children: t.label }, t.label))) }), _jsx(Rows, { data: data, onDone: setNotice })] }))] }));
}
/** The add-bill form: where it is (a search, or a biller chosen) is in the address, as
 * on the askama page, so the browser's back button works. */
function AddBill({ admin, params, choose, search, onDone, }) {
    const q = params.get("q")?.trim() ?? "";
    const billerId = params.get("biller");
    const [open, setOpen] = useState(params.has("add") || q !== "" || billerId != null);
    const [typed, setTyped] = useState(q);
    const found = useQuery({
        queryKey: ["billers", q],
        queryFn: () => api.get(`${API}/billers?q=${encodeURIComponent(q)}`),
        enabled: q !== "" && billerId == null,
    });
    const chosen = useQuery({
        queryKey: ["biller", billerId],
        queryFn: () => api.get(`${API}/billers/${encodeURIComponent(billerId)}`),
        enabled: billerId != null,
    });
    return (_jsxs("details", { className: "card new-form", id: "open", open: open, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsx("summary", { children: "+ Add bill" }), billerId != null ? (chosen.error ? (_jsxs("p", { className: "form-error", children: [chosen.error instanceof ApiFailure && chosen.error.status === 404
                        ? `Biller ${billerId} isn't in the directory.`
                        : said(chosen.error), " ", _jsx("a", { href: `${BASE}/bills#open`, onClick: (e) => (e.preventDefault(), choose(null)), children: "Search again" })] })) : chosen.data ? (_jsx(BillForm, { biller: chosen.data, admin: admin, again: () => choose(null), onDone: onDone })) : (_jsx("p", { className: "muted", children: "Loading\u2026" }))) : (_jsxs(_Fragment, { children: [_jsxs("form", { className: "form-grid accounts-form", role: "search", onSubmit: (e) => {
                            e.preventDefault();
                            search(typed.trim());
                        }, children: [_jsxs("label", { className: "wide", children: ["Biller ", _jsx("span", { className: "hint", children: "type at least 2 characters of its name" }), _jsx("input", { value: typed, onChange: (e) => setTyped(e.target.value), maxLength: 60, placeholder: "e.g. Power", required: true, minLength: 2 })] }), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", children: "Search" }) })] }), q !== "" &&
                        (found.error ? (_jsx("p", { className: "form-error", children: said(found.error) })) : !found.data ? (_jsx("p", { className: "muted", children: "Searching\u2026" })) : (_jsxs(_Fragment, { children: [found.data.length === 0 ? (_jsxs("p", { className: "muted", children: ["No biller's name contains \"", q, "\"."] })) : (_jsx("div", { className: "table-wrap", children: _jsxs("table", { className: "biller-results", children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Biller" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "City" }), _jsx("th", { children: "Paid" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Choose" }) })] }) }), _jsx("tbody", { children: found.data.map((b) => (_jsxs("tr", { children: [_jsx("td", { children: b.name }), _jsx("td", { children: b.category }), _jsx("td", { children: b.city }), _jsx("td", { children: b.paid_by }), _jsx("td", { className: "row-actions", children: _jsx("a", { className: "button small", href: `${BASE}/bills?biller=${b.id}#open`, onClick: (e) => (e.preventDefault(), choose(b.id)), children: "Choose" }) })] }, b.id))) })] }) })), _jsxs("p", { className: "muted", children: ["Not listed? ", _jsx("a", { href: `${BASE}/billers#add`, children: "Add it to the directory" }), " with its mailing address: it's paid by check until an admin adds its bank details."] })] })))] }))] }));
}
function BillForm({ biller, admin, again, onDone, }) {
    const queries = useQueryClient();
    const [number, setNumber] = useState("");
    const [nickname, setNickname] = useState("");
    const [owner, setOwner] = useState("");
    const [problem, setProblem] = useState(null);
    const add = useMutation({
        mutationFn: () => api.post(`${API}/bills`, { biller_id: Number(biller.id), customer_number: number, nickname, owner }),
        onSuccess: (done) => {
            onDone({ text: done.message, isError: false });
            void queries.invalidateQueries({ queryKey: ["bills"] });
            again();
        },
        // For safety the number isn't kept: it's typed again.
        onError: (e) => {
            setProblem(said(e));
            setNumber("");
        },
    });
    const submit = (e) => {
        e.preventDefault();
        onDone(null);
        add.mutate();
    };
    return (_jsxs(_Fragment, { children: [problem && _jsx("p", { className: "form-error", children: problem }), _jsxs("p", { children: [_jsx("strong", { children: biller.name }), " ", _jsxs("span", { className: "muted", children: ["\u00B7 ", biller.category, " \u00B7 ", biller.address, " \u00B7 paid ", biller.paid_by] }), " ", "\u00B7", " ", _jsx("a", { href: `${BASE}/bills#open`, onClick: (e) => (e.preventDefault(), again()), children: "choose another" })] }), _jsxs("form", { onSubmit: submit, className: "form-grid accounts-form", autoComplete: "off", children: [_jsxs("label", { children: ["Your account number ", _jsxs("span", { className: "hint", children: ["with ", biller.name, " (for a card, the card number)"] }), _jsx("input", { value: number, onChange: (e) => setNumber(e.target.value), maxLength: 30, placeholder: "e.g. 55012345", required: true, autoComplete: "off", className: "upper" })] }), _jsxs("label", { children: ["Nickname ", _jsxs("span", { className: "hint", children: ["optional: ", biller.name, " if blank"] }), _jsx("input", { value: nickname, onChange: (e) => setNickname(e.target.value), maxLength: 100, placeholder: "e.g. Electric" })] }), _jsxs("p", { className: "wide muted sensitive-note", children: ["Your account number is encrypted as soon as it reaches the Broker and from then on only shown as Xs and its last 4 characters. It goes with each payment (in the ACH entry, or on the check's memo line) so the biller knows whose bill is paid.", problem && " For your safety it isn't filled in again: please re-type it."] }), admin && (_jsxs("label", { children: ["Owner ", _jsx("span", { className: "hint", children: "blank: yours" }), _jsx("input", { value: owner, onChange: (e) => setOwner(e.target.value), maxLength: 64, placeholder: "an Identity user name", autoCapitalize: "off", spellCheck: false })] })), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: add.isPending, children: add.isPending ? "Adding…" : "Add bill" }) })] })] }));
}
function Rows({ data, onDone }) {
    if (data.rows.length === 0) {
        return (_jsx("section", { className: "card flush", children: _jsx("p", { className: "empty muted", children: data.filter ? `No ${data.filter} bills.` : 'No bills yet. Use "+ Add bill" above to add one.' }) }));
    }
    return (_jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Reference" }), _jsx("th", { children: "Nickname" }), _jsx("th", { children: "Biller" }), _jsx("th", { children: "Your number" }), _jsx("th", { children: "Opened" }), data.admin && _jsx("th", { children: "Owner" }), _jsx("th", { children: "Status" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.rows.map((b) => (_jsx(Bill, { b: b, admin: data.admin, onDone: onDone }, b.id))) })] }) }), data.rows.length >= data.limit && _jsxs("p", { className: "muted table-note", children: ["Showing the latest ", data.limit, "."] })] }));
}
function Bill({ b, admin, onDone }) {
    const queries = useQueryClient();
    const [owner, setOwner] = useState("");
    const write = useMutation({
        mutationFn: (w) => api.post(`${API}/bills/${b.id}/${w.path}`, w.body),
        onSuccess: (done) => {
            onDone({ text: done.message, isError: false });
            setOwner("");
        },
        onError: (e) => onDone({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["bills"] }),
    });
    const status = (next) => write.mutate({ path: "status", body: { status: next } });
    return (_jsxs(_Fragment, { children: [b.head && (_jsx("tr", { className: "owner-group", children: _jsxs("th", { colSpan: admin ? 8 : 7, scope: "rowgroup", children: [b.head.owner, " ", _jsxs("span", { className: "muted", children: ["\u00B7 ", b.head.count, b.head.totals && ` · ${b.head.totals}`] })] }) })), _jsxs("tr", { children: [_jsx("td", { children: _jsx("code", { children: b.account_ref }) }), _jsx("td", { children: b.nickname }), _jsx("td", { children: b.biller }), _jsx("td", { children: _jsx("span", { className: "masked", children: b.number }) }), _jsx("td", { className: "nowrap", children: b.opened }), admin && _jsx("td", { children: b.owner }), _jsx("td", { children: _jsx("span", { className: `status status-${b.status}`, children: b.status }) }), _jsxs("td", { className: "row-actions", children: [(b.can_freeze || b.can_unfreeze || b.can_close) && (_jsxs("div", { children: [b.can_freeze && (_jsx("button", { className: "small secondary", disabled: write.isPending, onClick: () => status("frozen"), children: "Freeze" })), b.can_unfreeze && (_jsx("button", { className: "small", disabled: write.isPending, onClick: () => status("active"), children: "Unfreeze" })), b.can_close && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small danger", children: "Close\u2026" }), _jsxs("div", { className: "confirm-box", children: [_jsxs("span", { children: ["Close ", _jsx("code", { children: b.account_ref }), " for good?"] }), _jsx("button", { className: "small danger-solid", disabled: write.isPending, onClick: () => status("closed"), children: "Yes, close" })] })] }))] })), admin && b.status !== "closed" && (_jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small secondary", children: "Give to\u2026" }), _jsxs("form", { className: "confirm-box", onSubmit: (e) => {
                                            e.preventDefault();
                                            write.mutate({ path: "owner", body: { owner } });
                                        }, children: [_jsxs("label", { children: ["New owner", " ", _jsx("input", { value: owner, onChange: (e) => setOwner(e.target.value), maxLength: 64, required: true, autoCapitalize: "off", spellCheck: false, placeholder: "user name" })] }), _jsx("button", { className: "small", disabled: write.isPending, children: "Give" })] })] }))] })] })] }));
}
