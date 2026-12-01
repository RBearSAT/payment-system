import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Identity's "Your account" (/identity/account): who you are, where you're signed in
// (End one, or Sign out everywhere), and changing your password, from
// /identity/api/account. The same page as services/identity/templates/account.html.
// Sign-in itself stays a server-rendered page.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiFailure, api, navigate } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/identity";
const API = `${BASE}/api/account`;
function said(e) {
    return e instanceof ApiFailure ? e.message : "Identity isn't responding just now. Try again shortly.";
}
export function YourAccount() {
    const { data, error } = useQuery({ queryKey: ["your-account"], queryFn: () => api.get(API) });
    const queries = useQueryClient();
    const [notice, setNotice] = useState(null);
    const answered = {
        onSuccess: (done) => setNotice({ text: done.message, isError: false }),
        onError: (e) => setNotice({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["your-account"] }),
    };
    const end = useMutation({ mutationFn: (id) => api.post(`${API}/sessions/${id}/end`, {}), ...answered });
    const everywhere = useMutation({
        mutationFn: () => api.post(`${API}/sign-out-everywhere`, {}),
        onSuccess: () => navigate.signedOut(),
        onError: answered.onError,
    });
    return (_jsxs(Layout, { base: BASE, title: "Your account", connectivity: false, children: [_jsx("h1", { children: "Your account" }), error ? (_jsx(ErrorCard, { error: error, back: { href: "/", label: "the Bank" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsxs("p", { className: "muted", children: ["Signed in as ", _jsx("strong", { children: data.user }), " (", data.role, "). This session ends at ", data.expires, " UTC unless you keep using it: 20 minutes after your last click."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), _jsxs("section", { className: "card flush", children: [_jsx("h2", { className: "card-title", children: "Where you're signed in" }), _jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Started (UTC)" }), _jsx("th", { children: "Last used (UTC)" }), _jsx("th", { children: "From" }), _jsx("th", { children: "Browser" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.sessions.map((s) => (_jsxs("tr", { children: [_jsx("td", { className: "nowrap", children: s.started }), _jsx("td", { className: "nowrap", children: s.last_seen }), _jsx("td", { children: s.from }), _jsx("td", { className: "muted", children: s.browser }), _jsx("td", { children: s.current ? (_jsx("span", { className: "muted", children: "this browser" })) : (_jsx("button", { className: "small danger", disabled: end.isPending, onClick: () => {
                                                                setNotice(null);
                                                                end.mutate(s.id);
                                                            }, children: "End" })) })] }, s.id))) })] }) }), _jsx("div", { className: "inline-form", children: _jsx("button", { className: "small danger", disabled: everywhere.isPending, onClick: () => everywhere.mutate(), children: "Sign out everywhere" }) })] }), _jsx(Password, { minLen: data.min_len, say: setNotice })] }))] }));
}
const noPasswords = { current_password: "", new_password: "", confirm_password: "" };
function Password({ minLen, say }) {
    const queries = useQueryClient();
    const [form, setForm] = useState(noPasswords);
    const change = useMutation({
        mutationFn: (sent) => api.post(`${API}/password`, sent),
        onSuccess: (done) => say({ text: done.message, isError: false }),
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["your-account"] }),
    });
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        say(null);
        change.mutate(form);
        // Passwords are never kept on the page, whatever the answer (as the form page).
        setForm(noPasswords);
    };
    return (_jsxs("section", { className: "card", children: [_jsx("h2", { className: "card-title", children: "Change your password" }), _jsx("p", { className: "muted", children: "Your other sessions end when it changes." }), _jsxs("form", { onSubmit: submit, className: "form-grid", autoComplete: "off", children: [_jsxs("label", { children: ["Current password", _jsx("input", { type: "password", value: form.current_password, onChange: field("current_password"), required: true, autoComplete: "current-password" })] }), _jsxs("label", { children: ["New password ", _jsxs("span", { className: "hint", children: ["at least ", minLen, " characters; not a common password or your name"] }), _jsx("input", { type: "password", value: form.new_password, onChange: field("new_password"), minLength: minLen, maxLength: 256, required: true, autoComplete: "new-password" })] }), _jsxs("label", { children: ["New password again", _jsx("input", { type: "password", value: form.confirm_password, onChange: field("confirm_password"), minLength: minLen, maxLength: 256, required: true, autoComplete: "new-password" })] }), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: change.isPending, children: change.isPending ? "Changing…" : "Change password" }) })] })] }));
}
