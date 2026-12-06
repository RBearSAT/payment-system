// The Bank's home page (/): a card per function the person may use, each with its
// health and headline numbers, from /api/home. The same page as
// services/bank/templates/home.html, with the Bank's own header (not a component's:
// the Bank has no {base}/api/app).
import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import type { Home as Data } from "../api/generated/Home";
import { ErrorCard } from "../Layout";
import { Brand } from "../Logo";
import { NoticesLink } from "../NoticesLink";

export function Home() {
  const { data, error } = useQuery({ queryKey: ["home"], queryFn: () => api.get<Data>("/api/home") });
  useEffect(() => {
    document.title = "Bank";
    document.body.className = "theme-money";
  }, []);
  return (
    <>
      <header>
        <Brand />
        <nav>
          <NoticesLink />
          <a href="/identity/account">Your account</a>
          {data?.is_admin && <a href="/identity/users">Users</a>}
          <form method="post" action="/identity/sign-out" className="inline-form">
            <button className="small secondary">Sign out</button>
          </form>
        </nav>
      </header>
      <main>
        {error ? (
          <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
        ) : !data ? (
          <p className="muted">Loading…</p>
        ) : (
          <Cards home={data} />
        )}
      </main>
    </>
  );
}

function Cards({ home }: { home: Data }) {
  return (
    <>
      <h1>Bank</h1>
      <p className="muted">
        Signed in as <strong>{home.user}</strong>. Everything the Bank does, one function per card.
      </p>
      <div className="hub-grid">
        {home.cards.map((c) => (
          <div key={c.href} className={`hub-card theme-${c.slug}`}>
            <div className="hub-card-head">
              <h2>
                <a href={c.href}>{c.name}</a>
              </h2>
              <span className={`hub-health ${c.up ? "ok" : "down"}`}>
                <span className="dot" aria-hidden="true"></span>
                {c.health}
              </span>
            </div>
            <p className="muted">{c.description}</p>
            {c.lines.length > 0 && (
              <dl className="hub-stats">
                {c.lines.map((l) => (
                  <div key={l.label}>
                    <dt>{l.label}</dt>
                    <dd>{l.value}</dd>
                  </div>
                ))}
              </dl>
            )}
            {c.links.length > 0 && (
              <p className="small">
                {c.links.map((l, i) => (
                  <span key={l.href}>
                    {i > 0 && " · "}
                    <a href={l.href}>{l.label}</a>
                  </span>
                ))}
              </p>
            )}
          </div>
        ))}
      </div>
      <p className="muted small demo-note">
        This Bank is a mock: no real money moves, and the correspondent bank on the other side of its files is a mock
        too. The deposits that existed when the ledger began were each given 10,000.00 USD of demo money, shown on
        their statements as a demo opening balance. A deposit opened since starts at 0.00 and is funded by an admin's
        cash deposit or an incoming payment.
      </p>
    </>
  );
}
