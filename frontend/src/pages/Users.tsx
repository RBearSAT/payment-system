// Identity's Users (/identity/users), for admins: add someone, make them an admin or a
// user, disable or enable them, set their password, from /identity/api/users. The same
// page as services/identity/templates/users.html. Nobody is deleted.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiFailure, api } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { UserRow } from "../api/generated/UserRow";
import type { Users as Data } from "../api/generated/Users";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/identity";
const API = `${BASE}/api/users`;

type Notice = { text: string; isError: boolean };
type Say = (n: Notice | null) => void;

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "Identity isn't responding just now. Try again shortly.";
}

export function Users() {
  const { data, error } = useQuery({ queryKey: ["users"], queryFn: () => api.get<Data>(API) });
  const [notice, setNotice] = useState<Notice | null>(null);
  return (
    <Layout base={BASE} title="Users" connectivity={false}>
      <h1>Users</h1>
      {error ? (
        <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <p className="muted">
            Who may sign in to the Payment System. Admins may also manage users here. Nobody is deleted: disable someone
            who leaves, so their name in the audit log stays theirs. Signed in as <strong>{data.me}</strong>.
          </p>
          {notice && (
            <p className={`notice${notice.isError ? " error" : ""}`} role="status">
              {notice.text}
            </p>
          )}
          <AddUser minLen={data.min_len} say={setNotice} />
          <section className="card flush">
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Name</th>
                    <th>Role</th>
                    <th>Status</th>
                    <th>Added (UTC)</th>
                    <th>Password set (UTC)</th>
                    <th>Authenticator (UTC)</th>
                    <th>
                      <span className="sr-only">Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {data.users.map((u) => (
                    <Row key={u.id} u={u} minLen={data.min_len} say={setNotice} />
                  ))}
                </tbody>
              </table>
            </div>
          </section>
        </>
      )}
    </Layout>
  );
}

const blank = { name: "", role: "user", password: "", confirm_password: "" };

function AddUser({ minLen, say }: { minLen: number; say: Say }) {
  const queries = useQueryClient();
  const [open, setOpen] = useState(false);
  const [form, setForm] = useState(blank);
  const [problem, setProblem] = useState<string | null>(null);
  const add = useMutation({
    mutationFn: (sent: typeof blank) => api.post<Done>(API, sent),
    onSuccess: (done) => {
      setProblem(null);
      setForm(blank);
      setOpen(false);
      say({ text: done.message, isError: false });
      void queries.invalidateQueries({ queryKey: ["users"] });
    },
    onError: (e) => setProblem(said(e)),
  });
  const field = (name: keyof typeof blank) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    add.mutate(form);
    // The name and role are kept through a refusal; the passwords never are.
    setForm((f) => ({ ...f, password: "", confirm_password: "" }));
  };
  return (
    <details className="card" open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>
        <strong>+ Add a user</strong>
      </summary>
      {problem && (
        <p className="notice error" role="status">
          {problem}
        </p>
      )}
      <form onSubmit={submit} className="form-grid" autoComplete="off">
        <label>
          Name <span className="hint">letters, digits, . _ - @</span>
          <input value={form.name} onChange={field("name")} maxLength={64} required autoComplete="off" />
        </label>
        <label>
          Role
          <select value={form.role} onChange={field("role")}>
            <option value="user">user</option>
            <option value="admin">admin</option>
          </select>
        </label>
        <label>
          Password <span className="hint">at least {minLen} characters; not a common password or the name</span>
          <input
            type="password"
            value={form.password}
            onChange={field("password")}
            minLength={minLen}
            maxLength={256}
            required
            autoComplete="new-password"
          />
        </label>
        <label>
          Password again
          <input
            type="password"
            value={form.confirm_password}
            onChange={field("confirm_password")}
            minLength={minLen}
            maxLength={256}
            required
            autoComplete="new-password"
          />
        </label>
        <div className="wide">
          <button type="submit" disabled={add.isPending}>
            {add.isPending ? "Adding…" : "Add user"}
          </button>
        </div>
      </form>
    </details>
  );
}

const noPasswords = { password: "", confirm_password: "" };

function Row({ u, minLen, say }: { u: UserRow; minLen: number; say: Say }) {
  const queries = useQueryClient();
  const [pw, setPw] = useState(noPasswords);
  const write = useMutation({
    mutationFn: (w: { path: string; body: unknown }) => api.post<Done>(`${API}/${u.id}${w.path}`, w.body),
    onSuccess: (done) => say({ text: done.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["users"] }),
  });
  const to = (change: string) => {
    say(null);
    write.mutate({ path: "", body: { to: change } });
  };
  const setPassword = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    write.mutate({ path: "/password", body: pw });
    setPw(noPasswords);
  };
  return (
    <tr>
      <td>
        <strong>{u.name}</strong>
        {u.is_me && <span className="muted"> (you)</span>}
      </td>
      <td>{u.role}</td>
      <td>{u.active ? "active" : <span className="muted">disabled</span>}</td>
      <td className="nowrap">{u.created}</td>
      <td className="nowrap">{u.password_changed}</td>
      <td className="nowrap">{u.authenticator}</td>
      <td>
        {!u.is_me && (
          <div className="inline-form">
            {u.role === "admin" ? (
              <button className="small secondary" disabled={write.isPending} onClick={() => to("user")}>
                Make user
              </button>
            ) : (
              <button className="small secondary" disabled={write.isPending} onClick={() => to("admin")}>
                Make admin
              </button>
            )}
            {u.active ? (
              <button className="small danger" disabled={write.isPending} onClick={() => to("disable")}>
                Disable
              </button>
            ) : (
              <button className="small" disabled={write.isPending} onClick={() => to("enable")}>
                Enable
              </button>
            )}
          </div>
        )}
        {!u.is_me && (
          <details className="confirm">
            <summary className="small secondary">New setup code…</summary>
            <div className="confirm-box">
              <p className="hint">
                Resets {u.name}'s authenticator app and ends their sessions. Give them the code in person.
              </p>
              <button
                className="small danger"
                disabled={write.isPending}
                onClick={() => {
                  say(null);
                  write.mutate({ path: "/setup-code", body: {} });
                }}
              >
                Reset and issue code
              </button>
            </div>
          </details>
        )}
        <details className="confirm">
          <summary className="small secondary">Set password…</summary>
          <div className="confirm-box">
            <form onSubmit={setPassword} className="inline-form" autoComplete="off">
              <input
                type="password"
                value={pw.password}
                onChange={(e) => setPw((p) => ({ ...p, password: e.target.value }))}
                minLength={minLen}
                maxLength={256}
                required
                placeholder="new password"
                autoComplete="new-password"
                aria-label={`New password for ${u.name}`}
              />
              <input
                type="password"
                value={pw.confirm_password}
                onChange={(e) => setPw((p) => ({ ...p, confirm_password: e.target.value }))}
                minLength={minLen}
                maxLength={256}
                required
                placeholder="again"
                autoComplete="new-password"
                aria-label={`New password again for ${u.name}`}
              />
              <button className="small" disabled={write.isPending}>
                Set
              </button>
            </form>
          </div>
        </details>
      </td>
    </tr>
  );
}
