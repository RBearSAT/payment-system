import { Fragment as _Fragment, jsx as _jsx, jsxs as _jsxs } from "react/jsx-runtime";
// Settlement (/money/settlement), for admins: each rail's pending count with Write file,
// what's awaiting the bank (Complete / Fail), the nostro check and the batches, from
// /money/settlement/api/overview; and one batch (/money/settlement/batches/:id) with its
// entries. The same pages as services/settlement-app/templates/settlement.html and
// batch.html. File contents and account numbers never reach the page.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams } from "react-router";
import { ApiFailure, api } from "../api/client";
import { ErrorCard, Layout } from "../Layout";
const BASE = "/money/settlement";
const API = `${BASE}/api`;
function said(e) {
    return e instanceof ApiFailure ? e.message : "The Bank isn't responding just now. Try again shortly.";
}
function NoticeLine({ notice }) {
    return (notice && (_jsx("p", { className: `notice${notice.isError ? " error" : ""}`, role: "status", children: notice.text })));
}
/** Complete / Fail for one instruction awaiting the bank. */
function ResultButtons({ id, say }) {
    const queries = useQueryClient();
    const record = useMutation({
        mutationFn: (status) => api.post(`${API}/results/${id}`, { status }),
        onSuccess: (done) => say({ text: done.message, isError: false }),
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
    });
    const go = (status) => {
        say(null);
        record.mutate(status);
    };
    return (_jsxs("div", { className: "inline-form", children: [_jsx("button", { className: "small", title: "The bank confirmed it", disabled: record.isPending, onClick: () => go("completed"), children: "Complete" }), _jsx("button", { className: "small secondary", title: "The bank rejected it", disabled: record.isPending, onClick: () => go("failed"), children: "Fail" })] }));
}
/** Another outbox's batch, finished by hand by an admin: released, or marked written. */
function FinishByHand({ id, finish, say }) {
    const queries = useQueryClient();
    const [reason, setReason] = useState("");
    const [confirmed, setConfirmed] = useState(false);
    const done = useMutation({
        mutationFn: (action) => api.post(`${API}/batches/${id}/finish`, { action, reason, confirmed }),
        onSuccess: (d) => say({ text: d.message, isError: false }),
        onError: (e) => say({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
    });
    const ready = reason.trim() !== "" && (!finish.needs_confirm || confirmed) && !done.isPending;
    const go = (action) => {
        say(null);
        done.mutate(action);
    };
    return (_jsxs("section", { className: "card", children: [_jsx("h2", { children: "Finish by hand" }), _jsx("p", { children: finish.note }), (finish.can_release || finish.can_write) && (_jsxs("div", { className: "form", children: [_jsxs("label", { children: ["Why", _jsx("input", { value: reason, maxLength: 300, onChange: (e) => setReason(e.target.value) })] }), finish.needs_confirm && (_jsxs("label", { className: "check", children: [_jsx("input", { type: "checkbox", checked: confirmed, onChange: (e) => setConfirmed(e.target.checked) }), " I checked whether its file was sent to the bank"] })), _jsxs("div", { className: "inline-form", children: [finish.can_release && (_jsx("button", { className: "secondary", disabled: !ready, onClick: () => go("release"), children: "Release" })), finish.can_write && (_jsx("button", { disabled: !ready, onClick: () => go("written"), children: "Mark written" }))] })] }))] }));
}
export function Settlement() {
    const { data, error } = useQuery({
        queryKey: ["settlement", "overview"],
        queryFn: () => api.get(`${API}/overview`),
    });
    const [notice, setNotice] = useState(null);
    const queries = useQueryClient();
    const write = useMutation({
        mutationFn: (rail) => api.post(`${API}/files`, { rail }),
        onSuccess: (w) => setNotice({ text: w.message, isError: w.is_error }),
        onError: (e) => setNotice({ text: said(e), isError: true }),
        onSettled: () => void queries.invalidateQueries({ queryKey: ["settlement"] }),
    });
    return (_jsx(Layout, { base: BASE, title: "Settlement", children: (app) => (_jsxs(_Fragment, { children: [_jsx("h1", { children: "Settlement" }), _jsx("p", { className: "muted", children: app.description }), error ? (_jsx(ErrorCard, { error: error, back: { href: "/money", label: "Money" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsxs(_Fragment, { children: [data.key_mismatch && (_jsx("p", { className: "notice error", role: "alert", children: data.key_mismatch })), data.rotation && _jsx("p", { className: "notice", children: data.rotation }), _jsx(NoticeLine, { notice: notice }), _jsx("div", { className: "rail-grid", children: data.rails.map((r) => (_jsxs("section", { className: "card rail-card", children: [_jsx("h2", { children: r.label }), _jsx("p", { className: "muted", children: r.format }), _jsxs("p", { className: "rail-count", children: [_jsx("strong", { children: r.pending }), " ", _jsx("span", { className: "muted", children: "pending" })] }), _jsx("button", { disabled: r.pending === 0 || data.key_mismatch != null || write.isPending, onClick: () => {
                                            setNotice(null);
                                            write.mutate(r.rail);
                                        }, children: write.isPending && write.variables === r.rail ? "Writing…" : `Write ${r.label} file` })] }, r.rail))) }), _jsxs("p", { className: "muted form-note", children: ["Writing a file re-checks each instruction's accounts, decrypts their numbers in memory only, and puts the file in the outbox (", _jsx("code", { children: data.outbox }), "). The instructions become ", _jsx("em", { children: "submitted" }), "; record the bank's answer below with Complete / Fail. A check file lists checks to print and mail to billers' addresses: record each one Complete once it's cashed. File contents are never shown here."] }), _jsx(Awaiting, { data: data, say: setNotice }), data.nostro_error && (_jsxs(_Fragment, { children: [_jsx("h2", { className: "hub-section", children: "Nostro accounts" }), _jsxs("p", { className: "notice error", role: "status", children: ["Couldn't check the nostro accounts: ", data.nostro_error] })] })), data.nostro && _jsx(NostroCheck, { n: data.nostro }), _jsx(Batches, { batches: data.batches })] }))] })) }));
}
function Awaiting({ data, say }) {
    return (_jsxs(_Fragment, { children: [_jsx("h2", { className: "hub-section", children: "Awaiting the bank" }), _jsx("section", { className: "card flush", children: data.awaiting.length === 0 ? (_jsx("p", { className: "empty muted", children: "Nothing is waiting for a bank result." })) : (_jsxs(_Fragment, { children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "#" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Reference" }), _jsx("th", { children: "Rail" }), _jsx("th", { className: "num", children: "Amount" }), _jsx("th", { children: "Batch" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Bank result" }) })] }) }), _jsx("tbody", { children: data.awaiting.map((a) => (_jsxs("tr", { children: [_jsx("td", { className: "muted", children: a.id }), _jsx("td", { children: a.kind }), _jsx("td", { children: a.reference }), _jsx("td", { className: "nowrap", children: a.rail }), _jsxs("td", { className: "num nowrap", children: [_jsx("strong", { children: a.amount }), " ", a.currency] }), _jsx("td", { children: _jsxs(Link, { to: `${BASE}/batches/${a.batch_id}`, children: ["#", a.batch_id] }) }), _jsx("td", { className: "row-actions", children: a.from_correspondent ? (_jsx("span", { className: "muted", title: "The correspondent bank answers; this app records it by itself", children: "Reported by the correspondent" })) : a.file_written ? (_jsx(ResultButtons, { id: a.id, say: say })) : (_jsx("span", { className: "muted", children: "File not written yet" })) })] }, a.id))) })] }) }), data.awaiting.length >= 200 && _jsx("p", { className: "muted table-note", children: "Showing the latest 200." })] })) })] }));
}
function NostroCheck({ n }) {
    return (_jsxs(_Fragment, { children: [_jsx("h2", { className: "hub-section", children: "Nostro accounts" }), _jsxs("p", { className: `notice${n.differences > 0 ? " error" : ""}`, role: "status", children: [n.differences === 0
                        ? "The Bank's accounts at the correspondent match the ledger, payment for payment."
                        : `${n.differences} difference${n.differences !== 1 ? "s" : ""} between the correspondent's statement and the ledger. Payments abroad keep going: look into each one below.`, n.truncated && " (The ledger had more lines than it sends: the check is incomplete.)"] }), _jsxs("section", { className: "card flush", children: [_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "Currency" }), _jsx("th", { className: "num", children: "Balance there" }), _jsx("th", { children: "Statement since" }), _jsx("th", { className: "num", children: "Moved (statement)" }), _jsx("th", { className: "num", children: "Moved (ledger)" }), _jsx("th", { children: "Check" })] }) }), _jsx("tbody", { children: n.rows.map((r) => (_jsxs("tr", { children: [_jsx("td", { children: _jsx("strong", { children: r.currency }) }), _jsx("td", { className: "num nowrap", children: r.balance }), _jsx("td", { className: "nowrap muted", children: r.since }), _jsx("td", { className: "num nowrap", children: r.correspondent_moved }), _jsx("td", { className: "num nowrap", children: r.ledger_moved }), _jsxs("td", { children: [r.differences.length === 0 ? (_jsx("span", { className: "status status-completed", children: "matches" })) : (_jsxs("span", { className: "status status-failed", children: [r.differences.length + r.more, " off"] })), r.waiting > 0 && _jsxs("span", { className: "muted", children: [" \u00B7 ", r.waiting, " paid, result not recorded yet"] }), r.differences.map((d, i) => (_jsxs("span", { children: [_jsx("br", {}), _jsx("span", { className: "muted", children: d })] }, i))), r.more > 0 && (_jsxs(_Fragment, { children: [_jsx("br", {}), _jsxs("span", { className: "muted", children: ["and ", r.more, " more"] })] }))] })] }, r.currency))) })] }) }), _jsxs("p", { className: "muted table-note", children: ["Exchange gain or loss on payments abroad so far (quoted, less what the currency cost at the correspondent's rate): ", _jsxs("strong", { children: [n.fx_gain_loss, " USD"] }), "."] })] })] }));
}
function Batches({ batches }) {
    return (_jsxs(_Fragment, { children: [_jsx("h2", { className: "hub-section", children: "Batches" }), _jsx("section", { className: "card flush", children: batches.length === 0 ? (_jsx("p", { className: "empty muted", children: "No files written yet." })) : (_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "#" }), _jsx("th", { children: "Created (UTC)" }), _jsx("th", { children: "Rail" }), _jsx("th", { className: "num", children: "Instructions" }), _jsx("th", { children: "Total" }), _jsx("th", { children: "File" }), _jsx("th", { children: "Status" })] }) }), _jsx("tbody", { children: batches.map((b) => (_jsxs("tr", { children: [_jsx("td", { children: _jsxs(Link, { to: `${BASE}/batches/${b.id}`, children: ["#", b.id] }) }), _jsx("td", { className: "nowrap", children: b.created }), _jsx("td", { children: b.rail }), _jsx("td", { className: "num", children: b.count }), _jsx("td", { className: "nowrap", children: b.totals }), _jsx("td", { children: b.file_name ? (_jsxs(_Fragment, { children: [_jsx("code", { children: b.file_name }), _jsx("br", {}), _jsxs("span", { className: "muted", title: `SHA-256 ${b.sha}`, children: ["SHA-256 ", b.sha_short, "\u2026"] })] })) : (b.error && _jsx("span", { className: "error", children: b.error })) }), _jsx("td", { children: _jsx("span", { className: `status batch-${b.status}`, children: b.status }) })] }, b.id))) })] }) })) })] }));
}
export function Batch() {
    const { id = "" } = useParams();
    const { data, error } = useQuery({
        queryKey: ["settlement", "batch", id],
        queryFn: () => api.get(`${API}/batches/${encodeURIComponent(id)}`),
    });
    const [notice, setNotice] = useState(null);
    return (_jsxs(Layout, { base: BASE, title: `Batch #${id}`, children: [_jsx("p", { className: "muted", children: _jsx(Link, { to: BASE, children: "\u2190 Settlement" }) }), error ? (_jsx(ErrorCard, { error: error, back: { href: BASE, label: "Settlement" } })) : !data ? (_jsx("p", { className: "muted", children: "Loading\u2026" })) : (_jsx(BatchDetail, { data: data, notice: notice, say: setNotice }))] }));
}
function BatchDetail({ data, notice, say }) {
    const b = data.batch;
    return (_jsxs(_Fragment, { children: [_jsxs("h1", { children: ["Batch #", b.id, " ", _jsx("span", { className: `status batch-${b.status}`, children: b.status })] }), _jsx(NoticeLine, { notice: notice }), _jsxs("section", { className: "card", children: [_jsxs("dl", { className: "quote", children: [_jsx("dt", { children: "Rail" }), _jsx("dd", { children: b.rail }), _jsx("dt", { children: "Created (UTC)" }), _jsx("dd", { children: b.created }), _jsx("dt", { children: "Instructions" }), _jsx("dd", { children: b.count }), _jsx("dt", { children: "Total" }), _jsx("dd", { children: b.totals }), b.file_name && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "File" }), _jsx("dd", { children: _jsx("code", { children: b.file_name }) }), _jsx("dt", { children: "SHA-256" }), _jsx("dd", { children: _jsx("code", { className: "wrap", children: b.sha }) })] })), data.correspondent_file_id && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "At the correspondent" }), _jsx("dd", { children: _jsx("code", { children: data.correspondent_file_id }) })] })), b.error && (_jsxs(_Fragment, { children: [_jsx("dt", { children: "Why it wasn't written" }), _jsx("dd", { className: "error", children: b.error })] }))] }), _jsx("p", { className: "muted", children: "The entries below are what the file holds, from the Bank's records: accounts are shown masked, as everywhere else, and the file itself is never opened here." })] }), data.finish && _jsx(FinishByHand, { id: b.id, finish: data.finish, say: say }), _jsx("h2", { className: "hub-section", children: "Entries" }), _jsx("section", { className: "card flush", children: data.entries.length === 0 ? (_jsx("p", { className: "empty muted", children: b.error ? "None: the batch was released, and its instructions went back to pending." : "No entries." })) : (_jsx("div", { className: "table-wrap", children: _jsxs("table", { children: [_jsx("thead", { children: _jsxs("tr", { children: [_jsx("th", { children: "#" }), _jsx("th", { children: "Kind" }), _jsx("th", { children: "Reference" }), _jsx("th", { children: "From" }), _jsx("th", { children: "To" }), _jsx("th", { className: "num", children: "Amount" }), _jsx("th", { children: "Status" }), _jsx("th", { children: _jsx("span", { className: "sr-only", children: "Bank result" }) })] }) }), _jsx("tbody", { children: data.entries.map((e) => (_jsxs("tr", { children: [_jsx("td", { className: "muted", children: e.id }), _jsx("td", { children: e.kind }), _jsx("td", { children: e.reference }), _jsx("td", { children: e.from }), _jsx("td", { children: e.to }), _jsxs("td", { className: "num nowrap", children: [_jsx("strong", { children: e.amount }), " ", e.currency, e.fx_note && (_jsxs(_Fragment, { children: [_jsx("br", {}), _jsx("span", { className: "muted", children: e.fx_note })] }))] }), _jsxs("td", { children: [_jsx("span", { className: `status status-${e.status}`, children: e.status }), e.failure_reason && (_jsxs(_Fragment, { children: [_jsx("br", {}), _jsx("span", { className: "muted", children: e.failure_reason })] }))] }), _jsx("td", { className: "row-actions", children: e.awaiting &&
                                                (data.can_record ? (_jsx(ResultButtons, { id: e.id, say: say })) : data.abroad ? (_jsx("span", { className: "muted", children: "Reported by the correspondent" })) : (_jsx("span", { className: "muted", children: "File not written yet" }))) })] }, e.id))) })] }) })) })] }));
}
