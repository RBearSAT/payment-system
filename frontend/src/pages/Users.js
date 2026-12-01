import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Identity's Users (/identity/users), for admins: add someone, make them an admin or a
// user, disable or enable them, set their password, from /identity/api/users. The same
// page as services/identity/templates/users.html. Nobody is deleted.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/identity";
const API = `${BASE}/api/users`;
function said(e) {
    return e instanceof ApiFailure ? e.message : "Identity isn't responding just now. Try again shortly.";
}
export function Users() {
    const { data, error } = useQuery({ queryKey: ["users"], queryFn: () => api.get(API) });
    const [notice, setNotice] = useState(null);
    return (_jsxs(Layout, { base: BASE, title: "Users", connectivity: false, children: [_jsx("h1", { children: "Users" }), error ? (_jsx(ErrorCard, { error: error, back: { href: "/", label: "the Bank" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [_jsxs("p", { className: "muted", children: ["Who may sign in to the Payment System. Admins may also manage users here. Nobody is deleted: disable someone who leaves, so their name in the audit log stays theirs. Signed in as ", _jsx("strong", { children: data.me }), "."] }), notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })), _jsx(AddUser, { minLen: data.min_len, say: setNotice }), _jsx("section", { className: "card flush", children: _jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Name" }), _jsx("th", { children: "Role" }), _jsx("th", { children: "Status" }), _jsx("th", { children: "Added (UTC)" }), _jsx("th", { children: "Password set (UTC)" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Actions" }) })] }) }), _jsx("tbody", { children: data.users.map((u) => (_jsx(Row, { u: u, minLen: data.min_len, say: setNotice }, u.id))) })] }) }) })] }))] }));
}
const blank = { name: "", role: "user", password: "", confirm_password: "" };
function AddUser({ minLen, say }) {
    const queries = useQueryClient();
    const [open, setOpen] = useState(false);
    const [form, setForm] = useState(blank);
    const [problem, setProblem] = useState(null);
    const add = useMutation({
        mutationFn: (sent) => api.post(API, sent),
        onSuccess: (done) => {
            setProblem(null);
            setForm(blank);
            setOpen(false);
            say({ text: done.message, isError: false });
            void queries.invalidateQueries({ queryKey: ["users"] });
        },
        onError: (e) => setProblem(said(e)),
    });
    const field = (name) => (e) => setForm((f) => ({ ...f, [name]: e.target.value }));
    const submit = (e) => {
        e.preventDefault();
        say(null);
        add.mutate(form);
        // The name and role are kept through a refusal; the passwords never are.
        setForm((f) => ({ ...f, password: "", confirm_password: "" }));
    };
    return (_jsxs("details", { className: "card", open: open, onToggle: (e) => setOpen(e.currentTarget.open), children: [_jsx("summary", { children: _jsx("strong", { children: "+ Add a user" }) }), problem && (_jsx("p", { className: "notice error", role: "status", children: problem })), _jsxs("form", { onSubmit: submit, className: "form-grid", autoComplete: "off", children: [_jsxs("label", { children: ["Name ", _jsx("span", { className: "hint", children: "letters, digits, . _ - @" }), _jsx("input", { value: form.name, onChange: field("name"), maxLength: 64, required: true, autoComplete: "off" })] }), _jsxs("label", { children: ["Role", _jsxs("select", { value: form.role, onChange: field("role"), children: [_jsx("option", { value: "user", children: "user" }), _jsx("option", { value: "admin", children: "admin" })] })] }), _jsxs("label", { children: ["Password ", _jsxs("span", { className: "hint", children: ["at least ", minLen, " characters; not a common password or the name"] }), _jsx("input", { type: "password", value: form.password, onChange: field("password"), minLength: minLen, maxLength: 256, required: true, autoComplete: "new-password" })] }), _jsxs("label", { children: ["Password again", _jsx("input", { type: "password", value: form.confirm_password, onChange: field("confirm_password"), minLength: minLen, maxLength: 256, required: true, autoComplete: "new-password" })] }), _jsx("div", { className: "wide", children: _jsx("button", { type: "submit", disabled: add.isPending, children: add.isPending ? "Adding…" : "Add user" }) })] })] }));
}
const noPasswords = { password: "", confirm_password: "" };
function Row({ u, minLen, say }) {
    const queries = useQueryClient();
    const [pw, setPw] = useState(noPasswords);
    const write = useMutation({
        mutationFn: (w) => api.post(`${API}/${u.id}${w.path}`, w.body),
        onSuccess: (done) => say({ text: done.message, isError: false }),
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["users"] }),
    });
    const to = (change) => {
        say(null);
        write.mutate({ path: "", body: { to: change } });
    };
    const setPassword = (e) => {
        e.preventDefault();
        say(null);
        write.mutate({ path: "/password", body: pw });
        setPw(noPasswords);
    };
    return (_jsxs("tr", { children: [_jsxs("td", { children: [_jsx("strong", { children: u.name }), u.is_me && _jsx("span", { className: "muted", children: " (you)" })] }), _jsx("td", { children: u.role }), _jsx("td", { children: u.active ? "active" : _jsx("span", { className: "muted", children: "disabled" }) }), _jsx("td", { className: "nowrap", children: u.created }), _jsx("td", { className: "nowrap", children: u.password_changed }), _jsxs("td", { children: [!u.is_me && (_jsxs("div", { className: "inline-form", children: [u.role === "admin" ? (_jsx("button", { className: "small secondary", disabled: write.isPending, onClick: () => to("user"), children: "Make user" })) : (_jsx("button", { className: "small secondary", disabled: write.isPending, onClick: () => to("admin"), children: "Make admin" })), u.active ? (_jsx("button", { className: "small danger", disabled: write.isPending, onClick: () => to("disable"), children: "Disable" })) : (_jsx("button", { className: "small", disabled: write.isPending, onClick: () => to("enable"), children: "Enable" }))] })), _jsxs("details", { className: "confirm", children: [_jsx("summary", { className: "small secondary", children: "Set password\u2026" }), _jsx("div", { className: "confirm-box", children: _jsxs("form", { onSubmit: setPassword, className: "inline-form", autoComplete: "off", children: [_jsx("input", { type: "password", value: pw.password, onChange: (e) => setPw((p) => ({ ...p, password: e.target.value })), minLength: minLen, maxLength: 256, required: true, placeholder: "new password", autoComplete: "new-password", "aria-label": `New password for ${u.name}` }), _jsx("input", { type: "password", value: pw.confirm_password, onChange: (e) => setPw((p) => ({ ...p, confirm_password: e.target.value })), minLength: minLen, maxLength: 256, required: true, placeholder: "again", autoComplete: "new-password", "aria-label": `New password again for ${u.name}` }), _jsx("button", { className: "small", disabled: write.isPending, children: "Set" })] }) })] })] })] }));
}
