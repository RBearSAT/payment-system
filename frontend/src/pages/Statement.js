import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// An account's statement (/accounts/accounts/:id): its balance and latest lines, from
// /accounts/api/accounts/:id. The same page as services/account-app/templates/statement.html.
import { useQuery } from "@tanstack/react-query";
import { useParams } from "react-router";
import { api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/accounts";
export function Statement() {
    const { id = "" } = useParams();
    // Both read here: TanStack re-renders for the fields read, and Body may first run
    // after the answer is in.
    const { data, error } = useQuery({
        queryKey: ["statement", id],
        queryFn: () => api.get(`${BASE}/api/accounts/${encodeURIComponent(id)}`),
    });
    return (_jsx(Layout, { base: BASE, title: data?.account.account_ref, children: (app) => _jsx(Body, { app: app, statement: { data, error } }) }));
}
function Body({ app, statement, }) {
    const back = (_jsx("p", { children: _jsx("a", { href: `${app.base}/`, children: "\u2190 Accounts" }) }));
    if (statement.error) {
        return (_jsxs(_Fragment, { children: [back, _jsx(ErrorCard, { error: statement.error, back: { href: `${app.base}/`, label: "Accounts" } })] }));
    }
    const s = statement.data;
    if (!s)
        return _jsx("p", { className: "muted", children: "Loading\u2026" });
    const a = s.account;
    return (_jsxs(_Fragment, { children: [back, _jsxs("h1", { children: [_jsx("code", { children: a.account_ref }), " \u00B7 ", a.name] }), _jsxs("p", { className: "muted", children: [a.kind, " \u00B7 ", _jsx("span", { className: "masked", children: a.number }), " \u00B7 ", a.status] }), _jsx("section", { className: "card", children: _jsxs("p", { children: [_jsxs("strong", { children: [a.balance_label, ":"] }), " ", a.balance, " ", a.currency, a.available !== "" && (_jsxs("span", { className: "muted", children: [" \u00B7 available ", a.available, " (payments out on their way are held)"] })), a.limit !== "" && _jsxs("span", { className: "muted", children: [" \u00B7 limit ", a.limit] })] }) }), _jsx("section", { className: "card flush", children: s.lines.length === 0 ? (_jsx("p", { className: "empty muted", children: "Nothing posted to it yet." })) : (_jsxs(_Fragment, { children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "When" }), _jsx("th", { children: "What" }), _jsx("th", { className: "num", children: "Amount" }), _jsxs("th", { className: "num", children: [a.balance_label, " after"] })] }) }), _jsx("tbody", { children: s.lines.map((l, i) => (_jsxs("tr", { children: [_jsx("td", { className: "nowrap", children: l.at }), _jsxs("td", { children: [l.what, l.instruction_id != null && _jsxs("span", { className: "muted", children: [" #", l.instruction_id] })] }), _jsxs("td", { className: "num nowrap", children: [l.is_credit && "+", l.amount] }), _jsx("td", { className: "num nowrap", children: l.balance })] }, i))) })] }) }), s.lines.length >= s.limit && _jsxs("p", { className: "muted table-note", children: ["Showing the latest ", s.limit, "."] })] })) })] }));
}
