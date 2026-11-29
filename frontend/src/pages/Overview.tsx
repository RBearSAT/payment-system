// Money's overview (/money): a card per component, with its health and headline
// numbers, and the Broker and its database below, from /money/api/overview. The same
// page as services/money-app/templates/hub.html. Each part degrades on its own: a
// component that's down says so, and without the Broker the cards have no numbers.
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Overview as OverviewData } from "../api/generated/Overview";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money";

export function Overview() {
  return (
    <Layout base={BASE} title="Money">
      {(app) => <Cards app={app} />}
    </Layout>
  );
}

function Cards({ app }: { app: AppHeader }) {
  const overview = useQuery({
    queryKey: ["overview"],
    queryFn: () => api.get<OverviewData>(`${BASE}/api/overview`),
  });
  if (overview.error) {
    return <ErrorCard error={overview.error} back={{ href: "/", label: "the Bank" }} />;
  }
  const data = overview.data;
  return (
    <>
      <h1>Money</h1>
      <p className="muted">{app.description}</p>

      {data?.broker_error && (
        <p className="notice error" role="status">
          {data.broker_error}
        </p>
      )}

      {!data ? (
        <p className="muted">Loading…</p>
      ) : (
        <>
          <div className="hub-grid">
            {data.cards.map((c) => (
              // Each card takes its app's colour from the theme class.
              <a key={c.url} className={`hub-card theme-${c.slug}`} href={c.url}>
                <div className="hub-card-head">
                  <h2>{c.name}</h2>
                  <span className={`hub-health ${c.up ? "ok" : "down"}`}>
                    <span className="dot" aria-hidden="true"></span>
                    {c.health}
                  </span>
                </div>
                <p className="muted">{c.description}</p>

                {c.stats.length > 0 && (
                  <dl className="hub-stats">
                    {c.stats.map((s) => (
                      <div key={s.label}>
                        <dt>{s.label}</dt>
                        <dd>{s.value}</dd>
                      </div>
                    ))}
                  </dl>
                )}

                {c.volumes.length > 0 && (
                  <p className="hub-volume">
                    <span className="muted">Completed</span>{" "}
                    {c.volumes.map((v, i) => (
                      <span key={v}>
                        {i > 0 && " · "}
                        <strong>{v}</strong>
                      </span>
                    ))}
                  </p>
                )}

                <span className="hub-open">Open {c.name} →</span>
              </a>
            ))}
          </div>

          <h2 className="hub-section">System</h2>
          <div className="hub-system">
            {data.broker ? (
              <>
                <div className="hub-system-item ok">
                  <span className="dot" aria-hidden="true"></span>
                  <strong>Payment Broker</strong>{" "}
                  <span className="muted">
                    up · <code>{data.broker.hostname}</code> · v{data.broker.version}
                  </span>
                </div>
                <div className={`hub-system-item ${data.broker.database_connected ? "ok" : "down"}`}>
                  <span className="dot" aria-hidden="true"></span>
                  <strong>Database</strong>{" "}
                  <span className="muted">
                    {data.broker.database_connected ? (
                      <>
                        connected · <code>{data.broker.database_target}</code>
                      </>
                    ) : (
                      "down"
                    )}
                  </span>
                </div>
              </>
            ) : (
              <>
                <div className="hub-system-item down">
                  <span className="dot" aria-hidden="true"></span>
                  <strong>Payment Broker</strong> <span className="muted">not responding</span>
                </div>
                <div className="hub-system-item">
                  <span className="dot" aria-hidden="true"></span>
                  <strong>Database</strong> <span className="muted">unknown</span>
                </div>
              </>
            )}
            <a className="hub-system-link" href={`${BASE}/connectivity`}>
              Full connectivity check →
            </a>
          </div>
        </>
      )}
    </>
  );
}
