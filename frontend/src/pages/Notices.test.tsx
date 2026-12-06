import { cleanup, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { NoticeList } from "../api/generated/NoticeList";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "bob",
  is_admin: false,
};

const list: NoticeList = {
  unread: 1,
  limit: 100,
  notices: [
    {
      id: 7,
      kind: "payment_failed",
      title: "Payment failed",
      message: "Payment #12 of 25.00 USD from ACC-00001001 failed: not enough money.",
      at: "2026-12-06 14:30",
      read: false,
      account_ref: "ACC-00001001",
    },
    {
      id: 3,
      kind: "statement",
      title: "Statement ready",
      message: "Your statement for ACC-00001001 for November 2026 is ready.",
      at: "2026-12-01 00:05",
      read: true,
      account_ref: "ACC-00001001",
    },
  ],
};

type Call = { path: string; method: string; body: unknown };

function show(data: NoticeList, unread = 1) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      if (p.endsWith("/api/notices/unread")) return Response.json({ unread });
      if (p.endsWith("/api/notices/read")) return Response.json({ unread: 0 });
      return Response.json(data);
    }),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={["/accounts/notices"]}>
        <App />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  return calls;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test("the notices, newest first, the unread one highlighted, then all marked read", async () => {
  const calls = show(list);
  const fresh = await screen.findByRole("listitem", { name: "Payment failed (new)" });
  expect(within(fresh).getByText(/failed: not enough money/)).toBeTruthy();
  expect(screen.getByRole("listitem", { name: "Statement ready" })).toBeTruthy();
  // Marked read up to the newest shown, once.
  await vi.waitFor(() => expect(calls.filter((c) => c.path.endsWith("/api/notices/read"))).toHaveLength(1));
  const mark = calls.find((c) => c.path.endsWith("/api/notices/read"));
  expect(mark).toMatchObject({ method: "POST", body: { up_to: 7 } });
  // The header's badge goes once they're read.
  await vi.waitFor(() => expect(screen.getByRole("link", { name: "Notices" })).toBeTruthy());
});

test("the header counts unread notices", async () => {
  show(list, 3);
  expect(await screen.findByRole("link", { name: "Notices, 3 unread" })).toBeTruthy();
});

test("nothing unread: nothing marked", async () => {
  const calls = show({ ...list, unread: 0, notices: list.notices.map((n) => ({ ...n, read: true })) }, 0);
  await screen.findByRole("listitem", { name: "Payment failed" });
  await new Promise((r) => setTimeout(r, 50));
  expect(calls.some((c) => c.path.endsWith("/api/notices/read"))).toBe(false);
});

test("no notices yet", async () => {
  show({ unread: 0, limit: 100, notices: [] }, 0);
  expect(await screen.findByText(/No notices/)).toBeTruthy();
});
