// Every component's Connectivity page ({base}/connectivity): its live check of each hop
// it depends on (the app → the Payment Broker → the database), from
// {base}/api/connectivity. Hosts, versions, timings and errors are for admins: the API
// leaves them out (null) for anyone else, who sees which hops are up. The same page as crates/common/templates/connectivity.html.
// One page for all of them: the component is the path it's under.
import { useQuery } from "@tanstack/react-query";
import { useLocation } from "react-router";
import { api } from "../api/client";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Connectivity as Check } from "../api/generated/Connectivity";
import { ErrorCard, Layout } from "../Layout";

const SUFFIX = "/connectivity";

/** The component this page is under: "/money/transfers/connectivity" → "/money/transfers". */
export function baseOf(pathname: string): string {
  return pathname.endsWith(SUFFIX) ? pathname.slice(0, -SUFFIX.length) : pathname;
}

export function Connectivity() {
  const base = baseOf(useLocation().pathname);
  return (
    <Layout base={base} title={(app) => `Connectivity · ${app.name}`}>
      {(app) => <Hops app={app} />}
    </Layout>
  );
}

const ms = (n: number) => `${n.toFixed(1)} ms`;

function Hops({ app }: { app: AppHeader }) {
  const check = useQuery({
    queryKey: ["connectivity", app.base],
    queryFn: () => api.get<Check>(`${app.base}/api/connectivity`),
  });

  const head = (
    <div className="section-head">
      <div>
        <h1>Connectivity</h1>
        <p className="muted">Live check of every hop the {app.name} app depends on.</p>
      </div>
      <a
        className="button"
        href={`${app.base}${SUFFIX}`}
        onClick={(e) => {
          e.preventDefault();
          void check.refetch();
        }}
      >
        {check.isFetching ? "Checking…" : "Check again"}
      </a>
    </div>
  );
  if (check.error) {
    return (
      <>
        {head}
        <ErrorCard error={check.error} back={{ href: app.base, label: app.name }} />
      </>
    );
  }
  const c = check.data;
  if (!c) {
    return (
      <>
        {head}
        <p className="muted">Checking…</p>
      </>
    );
  }
  const { broker, database } = c;
  return (
    <>
      {head}
      <ol className="chain">
        {/* Hop 1: this app. If it answered, it's up. */}
        <li className="hop ok">
          <div className="hop-head">
            <span className="dot" aria-hidden="true"></span>
            <h3>{app.name} app</h3>
            <span className="state">Up</span>
          </div>
          {c.app.hostname != null && (
            <dl>
              <dt>Host</dt>
              <dd>
                <code>{c.app.hostname}</code>
              </dd>
              <dt>Version</dt>
              <dd>{c.app.version}</dd>
            </dl>
          )}
        </li>

        {/* Hop 2: the Broker. */}
        <li className={`hop ${broker.reachable ? "ok" : "down"}`}>
          <div className="hop-head">
            <span className="dot" aria-hidden="true"></span>
            <h3>Payment Broker</h3>
            <span className="state">{broker.reachable ? "Up" : "Unreachable"}</span>
          </div>
          {broker.url != null && (
            <dl>
              <dt>Address</dt>
              <dd>
                <code>{broker.url}</code>
              </dd>
              {broker.hostname != null && (
                <>
                  <dt>Host</dt>
                  <dd>
                    <code>{broker.hostname}</code>
                  </dd>
                  <dt>Version</dt>
                  <dd>{broker.version}</dd>
                </>
              )}
              {broker.latency_ms != null && (
                <>
                  <dt>Round trip</dt>
                  <dd>{ms(broker.latency_ms)}</dd>
                </>
              )}
            </dl>
          )}
          {broker.error && <p className="error">{broker.error}</p>}
        </li>

        {/* Hop 3: the database, as the Broker sees it. */}
        <li className={`hop ${database.state}`}>
          <div className="hop-head">
            <span className="dot" aria-hidden="true"></span>
            <h3>Database</h3>
            <span className="state">
              {database.state === "ok" ? "Connected" : database.state === "down" ? "Down" : "Unknown"}
            </span>
          </div>
          {database.target != null && (
            <>
              <dl>
                <dt>Address</dt>
                <dd>
                  <code>{database.target}</code>
                </dd>
                {database.server_version && (
                  <>
                    <dt>Server</dt>
                    <dd>PostgreSQL {database.server_version}</dd>
                  </>
                )}
                {database.latency_ms != null && (
                  <>
                    <dt>Query</dt>
                    <dd>{ms(database.latency_ms)}</dd>
                  </>
                )}
              </dl>
              {database.error && <p className="error">{database.error}</p>}
            </>
          )}
          {database.state === "unknown" && <p className="muted">Can't check: the Broker didn't answer.</p>}
        </li>
      </ol>

      <p className="muted footnote">
        Checked {c.checked_at}
        {app.is_admin && (
          <>
            {" "}
            · JSON at <a href={`${app.base}/status`}>{app.base}/status</a>
          </>
        )}
      </p>
    </>
  );
}
