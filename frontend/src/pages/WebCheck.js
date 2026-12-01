import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Checks the frontend's wiring end to end: the Bank served the shell (so the session
// was good), nginx served this script, and the Bank's /api/shell answers as the person
// signed in.
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import { ErrorCard } from "../Layout";
export function WebCheck() {
    const shell = useQuery({
        queryKey: ["shell"],
        queryFn: () => api.get("/api/shell"),
    });
    return (_jsxs(_Fragment, { children: [_jsxs("header", { children: [_jsx("a", { className: "brand", href: "/", title: "Bank: every function", children: "Bank" }), _jsx("span", { className: "app-badge", children: "Frontend check" })] }), _jsx("main", { children: shell.error ? (_jsx(ErrorCard, { error: shell.error, back: { href: "/", label: "the Bank" } })) : (_jsxs("section", { className: "card", children: [_jsx("h1", { children: "Frontend check" }), _jsx("p", { children: "The React frontend is working." }), shell.data && (_jsxs(_Fragment, { children: [_jsxs("p", { children: ["Signed in as ", _jsx("strong", { children: shell.data.user }), shell.data.is_admin && " (an admin)", ", with ", shell.data.functions.length, " ", "functions:"] }), _jsx("ul", { children: shell.data.functions.map((f) => (_jsx("li", { children: _jsx("a", { href: f.href, children: f.name }) }, f.href))) })] })), _jsx("p", { children: _jsx("a", { href: "/", children: "\u2190 Back to the Bank" }) })] })) })] }));
}
