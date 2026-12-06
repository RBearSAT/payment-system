// The signed-in person's notices (/accounts/notices), from /accounts/api/notices: what
// the Bank has told them about their own accounts and payments, newest first. Opening
// the page marks what it shows as read; the ones that were unread stay highlighted
// until the next visit. Notices are kept for 12 months.
import { useEffect, useRef } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "../api/client";
import type { NoticeList } from "../api/generated/NoticeList";
import type { Unread } from "../api/generated/Unread";
import { ErrorCard, Layout } from "../Layout";
import { UNREAD_KEY } from "../NoticesLink";

const BASE = "/accounts";
const API = `${BASE}/api/notices`;

export function Notices() {
  // Fetched once per visit: refetching would lose which ones were unread.
  const { data, error } = useQuery({
    queryKey: ["notices"],
    queryFn: () => api.get<NoticeList>(API),
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  });
  const queries = useQueryClient();
  const read = useMutation({
    mutationFn: (upTo: number) => api.post<Unread>(`${API}/read`, { up_to: upTo }),
    onSuccess: (left) => queries.setQueryData(UNREAD_KEY, left),
  });
  // Mark them read once, up to the newest shown: one that arrives meanwhile stays unread.
  const marked = useRef(false);
  useEffect(() => {
    const newest = data?.notices[0];
    if (!newest || marked.current || !data.notices.some((n) => !n.read)) return;
    marked.current = true;
    read.mutate(newest.id);
  }, [data, read]);

  return (
    <Layout base={BASE} title="Notices">
      <h1>Notices</h1>
      <p className="muted">
        What the Bank has told you about your accounts and payments, newest first. Notices are kept for 12 months.
      </p>
      {error ? (
        <ErrorCard error={error} back={{ href: "/", label: "the Bank" }} />
      ) : !data ? (
        <p className="muted">Loading…</p>
      ) : data.notices.length === 0 ? (
        <section className="card">
          <p className="empty muted">No notices: nothing has happened that the Bank needed to tell you.</p>
        </section>
      ) : (
        <section className="card flush">
          <ul className="notice-list">
            {data.notices.map((n) => (
              <li key={n.id} className={n.read ? undefined : "unread"} aria-label={n.read ? n.title : `${n.title} (new)`}>
                <div className="notice-head">
                  <strong>{n.title}</strong>
                  {!n.read && <span className="count-badge">new</span>}
                  <span className="muted nowrap">{n.at}</span>
                </div>
                <p>{n.message}</p>
              </li>
            ))}
          </ul>
          {data.notices.length >= data.limit && (
            <p className="muted table-note">Showing the latest {data.limit}.</p>
          )}
        </section>
      )}
    </Layout>
  );
}
