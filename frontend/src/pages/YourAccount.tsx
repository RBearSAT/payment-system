// Identity's "Your account" (/identity/account): who you are, where you're signed in
// (End one, or Sign out everywhere), and changing your password, from
// /identity/api/account. The same page as services/identity/templates/account.html.
// Sign-in itself stays a server-rendered page.
import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiFailure, api, navigate } from "../api/client";
import type { Done } from "../api/generated/Done";
import type { RecoveryCodes } from "../api/generated/RecoveryCodes";
import type { YourAccount as Data } from "../api/generated/YourAccount";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/identity";
const API = `${BASE}/api/account`;

type Notice = { text: string; isError: boolean };

function said(e: unknown): string {
  return e instanceof ApiFailure ? e.message : "Identity isn't responding just now. Try again shortly.";
}

export function YourAccount() {
  const { data, error } = useQuery({ queryKey: ["your-account"], queryFn: () => api.get<Data>(API) });
  const queries = useQueryClient();
  const [notice, setNotice] = useState<Notice | null>(null);
  const answered = {
    onSuccess: (done: Done) => setNotice({ text: done.message, isError: false }),
    onError: (e: unknown) => setNotice({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["your-account"] }),
  };
  const end = useMutation({ mutationFn: (id: string) => api.post<Done>(`${API}/sessions/${id}/end`, {}), ...answered });
  const everywhere = useMutation({
    mutationFn: () => api.post<Done>(`${API}/sign-out-everywhere`, {}),
    onSuccess: () => navigate.signedOut(),
    onError: answered.onError,
  });
  return (
    <Layout base={BASE} title="Your account" connectivity={false}>
      <h1>Your account</h1>
      {error ? (
        <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <p className="muted">
            Signed in as <strong>{data.user}</strong> ({data.role}). This session ends at {data.expires} UTC unless you
            keep using it: 20 minutes after your last click.
          </p>
          <p>
            <a href="/accounts/notices">Your notices</a>
            <span className="muted">: what the Bank has told you about your accounts and payments.</span>
          </p>
          {notice && (
            <p className={`notice${notice.isError ? " error" : ""}`} role="status">
              {notice.text}
            </p>
          )}
          <section className="card flush">
            <h2 className="card-title">Where you're signed in</h2>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Started (UTC)</th>
                    <th>Last used (UTC)</th>
                    <th>From</th>
                    <th>Browser</th>
                    <th>
                      <span className="sr-only">Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {data.sessions.map((s) => (
                    <tr key={s.id}>
                      <td className="nowrap">{s.started}</td>
                      <td className="nowrap">{s.last_seen}</td>
                      <td>{s.from}</td>
                      <td className="muted">{s.browser}</td>
                      <td>
                        {s.current ? (
                          <span className="muted">this browser</span>
                        ) : (
                          <button
                            className="small danger"
                            disabled={end.isPending}
                            onClick={() => {
                              setNotice(null);
                              end.mutate(s.id);
                            }}
                          >
                            End
                          </button>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <div className="inline-form">
              <button className="small danger" disabled={everywhere.isPending} onClick={() => everywhere.mutate()}>
                Sign out everywhere
              </button>
            </div>
          </section>
          <Authenticator since={data.authenticator_since} left={data.recovery_codes_left} say={setNotice} />
          <Password minLen={data.min_len} say={setNotice} />
        </>
      )}
    </Layout>
  );
}

const noPasswords = { current_password: "", new_password: "", confirm_password: "" };

function Password({ minLen, say }: { minLen: number; say: (n: Notice | null) => void }) {
  const queries = useQueryClient();
  const [form, setForm] = useState(noPasswords);
  const change = useMutation({
    mutationFn: (sent: typeof noPasswords) => api.post<Done>(`${API}/password`, sent),
    onSuccess: (done) => say({ text: done.message, isError: false }),
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["your-account"] }),
  });
  const field = (name: keyof typeof noPasswords) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [name]: e.target.value }));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    change.mutate(form);
    // Passwords are never kept on the page, whatever the answer (as the form page).
    setForm(noPasswords);
  };
  return (
    <section className="card">
      <h2 className="card-title">Change your password</h2>
      <p className="muted">Your other sessions end when it changes.</p>
      <form onSubmit={submit} className="form-grid" autoComplete="off">
        <label>
          Current password
          <input
            type="password"
            value={form.current_password}
            onChange={field("current_password")}
            required
            autoComplete="current-password"
          />
        </label>
        <label>
          New password <span className="hint">at least {minLen} characters; not a common password or your name</span>
          <input
            type="password"
            value={form.new_password}
            onChange={field("new_password")}
            minLength={minLen}
            maxLength={256}
            required
            autoComplete="new-password"
          />
        </label>
        <label>
          New password again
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
          <button type="submit" disabled={change.isPending}>
            {change.isPending ? "Changing…" : "Change password"}
          </button>
        </div>
      </form>
    </section>
  );
}

function Authenticator({ since, left, say }: { since: string; left: number; say: (n: Notice | null) => void }) {
  const queries = useQueryClient();
  const [code, setCode] = useState("");
  // Shown once, from the answer; never fetched again.
  const [codes, setCodes] = useState<string[] | null>(null);
  const renew = useMutation({
    mutationFn: (sent: { code: string }) => api.post<RecoveryCodes>(`${API}/recovery-codes`, sent),
    onSuccess: (got) => {
      setCodes(got.codes);
      say({ text: got.message, isError: false });
    },
    onError: (e) => say({ text: said(e), isError: true }),
    onSettled: () => void queries.invalidateQueries({ queryKey: ["your-account"] }),
  });
  const submit = (e: FormEvent) => {
    e.preventDefault();
    say(null);
    setCodes(null);
    renew.mutate({ code });
    setCode("");
  };
  return (
    <section className="card">
      <h2 className="card-title">Authenticator app</h2>
      {since ? (
        <p className="muted">
          Set up {since} UTC. You have {left} unused recovery {left === 1 ? "code" : "codes"}. Lost your phone? Ask an
          admin for a new setup code.
        </p>
      ) : (
        <p className="muted">Not set up.</p>
      )}
      {codes && (
        <ol className="codes" aria-label="Your new recovery codes">
          {codes.map((c) => (
            <li key={c}>{c}</li>
          ))}
        </ol>
      )}
      {since && (
        <form onSubmit={submit} className="inline-form" autoComplete="off">
          <input
            value={code}
            onChange={(e) => setCode(e.target.value)}
            inputMode="numeric"
            maxLength={16}
            required
            placeholder="code from your app"
            autoComplete="one-time-code"
            aria-label="The code your authenticator app shows now"
          />
          <button className="small" disabled={renew.isPending}>
            New recovery codes
          </button>
        </form>
      )}
    </section>
  );
}
