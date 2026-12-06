// "Notices (3)" in every page's header: the signed-in person's unread notices, from
// Account Management (/accounts/api/notices/unread), linking to the Notices page. If
// Account Management can't be reached, it's a plain link: the header never fails for it.
import { useQuery } from "@tanstack/react-query";
import { api } from "./api/client";
import type { Unread } from "./api/generated/Unread";

export const NOTICES_PAGE = "/accounts/notices";
export const UNREAD_KEY = ["notices", "unread"];

export function NoticesLink() {
  const { data } = useQuery({
    queryKey: UNREAD_KEY,
    queryFn: () => api.get<Unread>("/accounts/api/notices/unread"),
    // A new notice shows within a minute, without a reload.
    refetchInterval: 60_000,
    retry: false,
  });
  const unread = typeof data?.unread === "number" && data.unread > 0 ? data.unread : 0;
  return (
    <a href={NOTICES_PAGE} aria-label={unread > 0 ? `Notices, ${unread} unread` : "Notices"}>
      Notices
      {unread > 0 && <span className="count-badge">{unread > 99 ? "99+" : unread}</span>}
    </a>
  );
}
