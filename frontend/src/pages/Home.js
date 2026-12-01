import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// The Bank's home page (/): a card per function the person may use, each with its
// health and headline numbers, from /api/home. The same page as
// services/bank/templates/home.html, with the Bank's own header (not a component's:
// the Bank has no {base}/api/app).
import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import { ErrorCard } from "../Layout";
export function Home() {
    const { data, error } = useQuery({ queryKey: ["home"], queryFn: () => api.get("/api/home") });
    useEffect(() => {
        document.title = "Bank";
        document.body.className = "theme-money";
    }, []);
    return (_jsxs(_Fragment, { children: [_jsxs("header", { children: [_jsx("a", { className: "brand", href: "/", title: "Bank: every function", children: "Bank" }), _jsxs("nav", { children: [_jsx("a", { href: "/identity/account", children: "Your account" }), data?.is_admin && _jsx("a", { href: "/identity/users", children: "Users" }), _jsx("form", { method: "post", action: "/identity/sign-out", className: "inline-form", children: _jsx("button", { className: "small secondary", children: "Sign out" }) })] })] }), _jsx("main", { children: error ? (_jsx(ErrorCard, { error: error, back: { href: "/", label: "the Bank" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsx(Cards, { home: data })) })] }));
}
function Cards({ home }) {
    return (_jsxs(_Fragment, { children: [_jsx("h1", { children: "Bank" }), _jsxs("p", { className: "muted", children: ["Signed in as ", _jsx("strong", { children: home.user }), ". Everything the Bank does, one function per card."] }), _jsx("div", { className: "hub-grid", children: home.cards.map((c) => (_jsxs("div", { className: `hub-card theme-${c.slug}`, children: [_jsxs("div", { className: "hub-card-head", children: [_jsx("h2", { children: _jsx("a", { href: c.href, children: c.name }) }), _jsxs("span", { className: `hub-health ${c.up ? "ok" : "down"}`, children: [_jsx("span", { className: "dot", "aria-hidden": "true" }), c.health] })] }), _jsx("p", { className: "muted", children: c.description }), c.lines.length > 0 && (_jsx("dl", { className: "hub-stats", children: c.lines.map((l) => (_jsxs("div", { children: [_jsx("dt", { children: l.label }), _jsx("dd", { children: l.value })] }, l.label))) })), c.links.length > 0 && (_jsx("p", { className: "small", children: c.links.map((l, i) => (_jsxs("span", { children: [i > 0 && " · ", _jsx("a", { href: l.href, children: l.label })] }, l.href))) }))] }, c.href))) }), _jsx("p", { className: "muted small demo-note", children: "This Bank is a mock: no real money moves, and the correspondent bank on the other side of its files is a mock too. The deposits that existed when the ledger began were each given 10,000.00 USD of demo money, shown on their statements as a demo opening balance. A deposit opened since starts at 0.00 and is funded by an admin's cash deposit or an incoming payment." })] }));
}
