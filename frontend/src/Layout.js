import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// An app's page: the Bank's header with the app's badge and links, then the page. The
// header comes from the app's own API ({base}/api/app), so its links and theme stay
// the app's to say. The styles are src/style.css (imported in main.tsx).
import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, ApiFailure } from "./api/client";
export function Layout({ base, title, connectivity = true, children, }) {
    const header = useQuery({
        queryKey: ["app", base],
        queryFn: () => api.get(`${base}/api/app`),
        staleTime: Infinity,
    });
    const app = header.data;
    const named = typeof title === "function" ? (app ? title(app) : undefined) : title;
    useEffect(() => {
        document.title = `${named ?? app?.name ?? "Bank"} · Bank`;
    }, [named, app?.name]);
    useEffect(() => {
        if (!app)
            return;
        const theme = `theme-${app.slug}`;
        document.body.classList.add(theme);
        return () => document.body.classList.remove(theme);
    }, [app]);
    return (_jsxs(_Fragment, { children: [_jsxs("header", { children: [_jsx("a", { className: "brand", href: "/", title: "Bank: every function", children: "Bank" }), app && _jsx("span", { className: "app-badge", children: app.name }), _jsxs("nav", { children: [app?.nav.map((link) => (_jsx("a", { href: link.href, children: link.label }, link.href))), connectivity && _jsx("a", { href: `${base}/connectivity`, children: "Connectivity" }), _jsx("a", { href: "/identity/account", children: "Your account" }), _jsx("form", { method: "post", action: "/identity/sign-out", className: "inline-form", children: _jsx("button", { className: "small secondary", children: "Sign out" }) })] })] }), _jsx("main", { children: header.error ? (_jsx(ErrorCard, { error: header.error, back: { href: "/", label: "the Bank" } })) : (app && (typeof children === "function" ? children(app) : children)) })] }));
}
/** An error, as the error pages show one. */
export function ErrorCard({ error, back, }) {
    const failure = error instanceof ApiFailure
        ? error
        : new ApiFailure(0, {
            error: "unavailable",
            title: "Service unavailable",
            message: "The Bank isn't responding just now. Try again shortly.",
        });
    return (_jsxs("section", { className: "card", children: [_jsxs("h1", { children: [failure.title, failure.status > 0 && _jsxs("span", { className: "muted", children: [" (", failure.status, ")"] })] }), _jsx("p", { children: failure.message }), _jsx("p", { children: _jsxs("a", { href: back.href, children: ["\u2190 Back to ", back.label] }) }), failure.requestId && (_jsxs("p", { className: "muted", children: ["Reference: ", _jsx("code", { children: failure.requestId })] }))] }));
}
