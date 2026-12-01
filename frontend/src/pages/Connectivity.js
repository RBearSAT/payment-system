import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Every component's Connectivity page ({base}/connectivity): its live check of each hop
// it depends on (the app → the Payment Broker → the database), from
// {base}/api/connectivity. The same page as crates/common/templates/connectivity.html.
// One page for all of them: the component is the path it's under.
import { useQuery } from "@tanstack/react-query";
import { useLocation } from "react-router";
import { api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const SUFFIX = "/connectivity";
/** The component this page is under: "/money/transfers/connectivity" → "/money/transfers". */
export function baseOf(pathname) {
    return pathname.endsWith(SUFFIX) ? pathname.slice(0, -SUFFIX.length) : pathname;
}
export function Connectivity() {
    const base = baseOf(useLocation().pathname);
    return (_jsx(Layout, { base: base, title: (app) => `Connectivity · ${app.name}`, children: (app) => _jsx(Hops, { app: app }) }));
}
const ms = (n) => `${n.toFixed(1)} ms`;
function Hops({ app }) {
    const check = useQuery({
        queryKey: ["connectivity", app.base],
        queryFn: () => api.get(`${app.base}/api/connectivity`),
    });
    const head = (_jsxs("div", { className: "section-head", children: [_jsxs("div", { children: [_jsx("h1", { children: "Connectivity" }), _jsxs("p", { className: "muted", children: ["Live check of every hop the ", app.name, " app depends on."] })] }), _jsx("a", { className: "button", href: `${app.base}${SUFFIX}`, onClick: (e) => {
                    e.preventDefault();
                    void check.refetch();
                }, children: check.isFetching ? "Checking…" : "Check again" })] }));
    if (check.error) {
        return (_jsxs(_Fragment, { children: [head, _jsx(ErrorCard, { error: check.error, back: { href: app.base, label: app.name } })] }));
    }
    const c = check.data;
    if (!c) {
        return (_jsxs(_Fragment, { children: [head, _jsx("p", { className: "muted", children: "Checking\u2026" })] }));
    }
    const { broker, database } = c;
    return (_jsxs(_Fragment, { children: [head, _jsxs("ol", { className: "chain", children: [_jsxs("li", { className: "hop ok", children: [_jsxs("div", { className: "hop-head", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsxs("h3", { children: [app.name, " app"] }), _jsx("span", { className: "state", children: "Up" })] }), _jsxs("dl", { children: [_jsx("dt", { children: "Host" }), _jsx("dd", { children: _jsx("code", { children: c.app.hostname }) }), _jsx("dt", { children: "Version" }), _jsx("dd", { children: c.app.version })] })] }), _jsxs("li", { className: `hop ${broker.reachable ? "ok" : "down"}`, children: [_jsxs("div", { className: "hop-head", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("h3", { children: "Payment Broker" }), _jsx("span", { className: "state", children: broker.reachable ? "Up" : "Unreachable" })] }), _jsxs("dl", { children: [_jsx("dt", { children: "Address" }), _jsx("dd", { children: _jsx("code", { children: broker.url }) }), broker.hostname != null && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Host" }), _jsx("dd", { children: _jsx("code", { children: broker.hostname }) }), _jsx("dt", { children: "Version" }), _jsx("dd", { children: broker.version })] })), broker.latency_ms != null && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Round trip" }), _jsx("dd", { children: ms(broker.latency_ms) })] }))] }), broker.error && _jsx("p", { className: "error", children: broker.error })] }), _jsxs("li", { className: `hop ${database.state}`, children: [_jsxs("div", { className: "hop-head", children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), _jsx("h3", { children: "Database" }), _jsx("span", { className: "state", children: database.state === "ok" ? "Connected" : database.state === "down" ? "Down" : "Unknown" })] }), database.target != null ? (_jsxs(_Fragment, { children: [_jsxs("dl", { children: [_jsx("dt", { children: "Address" }), _jsx("dd", { children: _jsx("code", { children: database.target }) }), database.server_version && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Server" }), _jsxs("dd", { children: ["PostgreSQL ", database.server_version] })] })), database.latency_ms != null && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Query" }), _jsx("dd", { children: ms(database.latency_ms) })] }))] }), database.error && _jsx("p", { className: "error", children: database.error })] })) : (_jsx("p", { className: "muted", children: "Can't check: the Broker didn't answer." }))] })] }), _jsxs("p", { className: "muted footnote", children: ["Checked ", c.checked_at, " \u00B7 JSON at ", _jsxs("a", { href: `${app.base}/status`, children: [app.base, "/status"] })] })] }));
}
