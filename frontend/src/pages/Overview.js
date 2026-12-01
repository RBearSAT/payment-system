import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Money's overview (/money): a card per component, with its health and headline
// numbers, and the Broker and its database below, from /money/api/overview. The same
// page as services/money-app/templates/hub.html. Each part degrades on its own: a
// component that's down says so, and without the Broker the cards have no numbers.
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/money";
export function Overview() {
    return (_jsx(Layout, { base: BASE, title: "Money", children: (app) => _jsx(Cards, { app: app }) }));
}
function Cards({ app }) {
    const overview = useQuery({
        queryKey: ["overview"],
        queryFn: () => api.get(`${BASE}/api/overview`),
    });
    if (overview.error) {
        return _jsx(ErrorCard, { error: overview.error, back: { href: "/", label: "the Bank" } });
    }
    const data = overview.data;
    return (_jsxs(_Fragment, { children: [_jsx("h1", { children: "Money" }), _jsx("p", { className: "muted", children: app.description }), data?.broker_error && (_jsx("p", { className: "notice error", role: "status", children: data.broker_error })), !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsx("div", { className: "hub-grid", children: data.cards.map((c) => (_jsxs("a", { className: `hub-card theme-${c.slug}`, href: c.url, children: [_jsxs("div", { className: "hub-card-head", children: [_jsx("h2", { children: c.name }), _jsxs("span", { className: `hub-health ${c.up ? "ok" : "down"}`, children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), c.health] })] }), _jsx("p", { className: "muted", children: c.description }), c.stats.length > 0 && (_jsx("dl", { className: "hub-stats", children: c.stats.map((s) => (_jsxs("div", { children: [_jsx("dt", { children: s.label }), _jsx("dd", { children: s.value })] }, s.label))) })), c.volumes.length > 0 && (_jsxs("p", { className: "hub-volume", children: [_jsx("span", { className: "muted", children: "Completed" }), " ", c.volumes.map((v, i) => (_jsxs("span", { children: [i > 0 && " · ", _jsx("strong", { children: v })] }, v)))] })), _jsxs("span", { className: "hub-open", children: ["Open ", c.name, " \u2192"] })] }, c.url))) }), _jsx("h2", { className: "hub-section", children: "System" }), _jsxs("div", { className: "hub-system", children: [data.broker ? (_jsxs(_Fragment, { children: [_jsxs("div", { className: "hub-system-item ok", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("strong", { children: "Payment Broker" }), " ", _jsxs("span", { className: "muted", children: ["up \u00B7 ", _jsx("code", { children: data.broker.hostname }), " \u00B7 v", data.broker.version] })] }), _jsxs("div", { className: `hub-system-item ${data.broker.database_connected ? "ok" : "down"}`, children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("strong", { children: "Database" }), " ", _jsx("span", { className: "muted", children: data.broker.database_connected ? (_jsxs(_Fragment, { children: ["connected \u00B7 ", _jsx("code", { children: data.broker.database_target })] })) : ("down") })] })] })) : (_jsxs(_Fragment, { children: [_jsxs("div", { className: "hub-system-item down", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("strong", { children: "Payment Broker" }), " ", _jsx("span", { className: "muted", children: "not responding" })] }), _jsxs("div", { className: "hub-system-item", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("strong", { children: "Database" }), " ", _jsx("span", { className: "muted", children: "unknown" })] })] })), _jsx("a", { className: "hub-system-link", href: `${BASE}/connectivity`, children: "Full connectivity check \u2192" })] })] }))] }));
}
