// Money's Activity page (/money/activity): the Broker's audit log, newest first, from
// /money/api/activity. The same page as services/money-app/templates/activity.html:
// an admin sees everyone's changes and may pick one person's (?actor=); a user sees
// only their own. Picking a person stays in the page, without loading it again.
import { useQuery } from "@tanstack/react-query";
import { Link, useSearchParams } from "react-router";
import { api } from "../api/client";
import type { Activity as ActivityData } from "../api/generated/Activity";
import { ErrorCard, Layout } from "../Layout";

const BASE = "/money";

export function Activity() {
  return (
    <Layout base={BASE} title="Activity · Money">
      <ActivityTable />
    </Layout>
  );
}

function ActivityTable() {
  const [params] = useSearchParams();
  const actor = params.get("actor") ?? "";
  const activity = useQuery({
    queryKey: ["activity", actor],
    queryFn: () =>
      api.get<ActivityData>(
        `${BASE}/api/activity${actor ? `?actor=${encodeURIComponent(actor)}` : ""}`,
      ),
  });

  if (activity.error) {
    return <ErrorCard error={activity.error} back={{ href: `${BASE}/activity`, label: "Activity" }} />;
  }
  const data = activity.data;
  return (
    <>
      <h1>Activity</h1>
      <p className="muted">
        {data?.admin === false ? "Every change you made" : "Every change"}, who made it and when,
        newest first{data && ` (${data.rows.length} shown)`}. Entries can be added but never
        changed or removed.
        {data?.admin && data.actor && (
          <>
            {" "}
            Only <strong>{data.actor}</strong>'s changes:{" "}
            <Link to={`${BASE}/activity`}>show everyone's</Link>.
          </>
        )}
      </p>

      <section className="card flush">
        {!data ? (
          <p className="empty muted">Loading…</p>
        ) : data.rows.length === 0 ? (
          <p className="empty muted">No changes recorded yet.</p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>When (UTC)</th>
                  <th>Who</th>
                  <th>From</th>
                  <th>Did</th>
                  <th>To</th>
                  <th>Details</th>
                  <th title="The request that made the change, as named in the logs">Request</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((r) => (
                  <tr key={r.id}>
                    <td className="nowrap">{r.at}</td>
                    <td>
                      <Link to={`${BASE}/activity?actor=${encodeURIComponent(r.actor)}`}>{r.actor}</Link>
                    </td>
                    <td className="muted nowrap">{r.via}</td>
                    <td className="nowrap">
                      <code>{r.action}</code>
                    </td>
                    <td className="nowrap">{r.target}</td>
                    <td>{r.detail}</td>
                    <td className="muted nowrap">{r.request_id && <code>{r.request_id}</code>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}
