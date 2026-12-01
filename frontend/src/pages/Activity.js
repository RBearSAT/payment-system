import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Money's Activity page (/money/activity): the Broker's audit log, newest first, from
// /money/api/activity. The same page as services/money-app/templates/activity.html:
// an admin sees everyone's changes and may pick one person's (?actor=); a user sees
// only their own. Picking a person stays in the page, without loading it again.
import { useQuery } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/money";
export function Activity() {
    return (_jsx(Layout, { base: BASE, title: "Activity \u00B7 Money", children: _jsx(ActivityTable, {}) }));
}
function ActivityTable() {
    const [params] = useSearchParams();
    const actor = params.get("actor") ?? "";
    const activity = useQuery({
        queryKey: ["activity", actor],
        queryFn: () => api.get(`${BASE}/api/activity${actor ? `?actor=${encodeURIComponent(actor)}` : ""}`),
    });
    if (activity.error) {
        return _jsx(ErrorCard, { error: activity.error, back: { href: `${BASE}/activity`, label: "Activity" } });
    }
    const data = activity.data;
    return (_jsxs(_Fragment, { children: [_jsx("h1", { children: "Activity" }), _jsxs("p", { className: "muted", children: [data?.admin === false ? "Every change you made" : "Every change", ", who made it and when, newest first", data && ` (${data.rows.length} shown)`, ". Entries can be added but never changed or removed.", data?.admin && data.actor && (_jsxs(_Fragment, { children: [" ", "Only ", _jsx("strong", { children: data.actor }), "'s changes:", " ", _jsx(Link, { to: `${BASE}/activity`, children: "show everyone's" }), "."] }))] }), _jsx("section", { className: "card flush", children: !data ? (_jsx("p", { className: "empty muted", children: "Loading\u2026" })) : data.rows.length === 0 ? (_jsx("p", { className: "empty muted", children: "No changes recorded yet." })) : (_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "When (UTC)" }), _jsx("th", { children: "Who" }), _jsx("th", { children: "From" }), _jsx("th", { children: "Did" }), _jsx("th", { children: "To" }), _jsx("th", { children: "Details" }), _jsx("th", { title: "The request that made the change, as named in the logs", children: "Request" })] }) }), _jsx("tbody", { children: data.rows.map((r) => (_jsxs("tr", { children: [_jsx("td", { className: "nowrap", children: r.at }), _jsx("td", { children: _jsx(Link, { to: `${BASE}/activity?actor=${encodeURIComponent(r.actor)}`, children: r.actor }) }), _jsx("td", { className: "muted nowrap", children: r.via }), _jsx("td", { className: "nowrap", children: _jsx("code", { children: r.action }) }), _jsx("td", { className: "nowrap", children: r.target }), _jsx("td", { children: r.detail }), _jsx("td", { className: "muted nowrap", children: r.request_id && _jsx("code", { children: r.request_id }) })] }, r.id))) })] }) })) })] }));
}
