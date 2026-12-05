import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Days } from "../api/generated/Days";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const days: Days = {
  currency: "USD",
  limit: 62,
  rows: [
    {
      day: "2026-12-01",
      weekday: "Tue",
      closed_at: "2026-12-02 05:05 UTC",
      closed_by: "alice",
      deposits: 3,
      accrued: "1.20",
      month_end: null,
    },
    {
      day: "2026-11-30",
      weekday: "Mon",
      closed_at: "2026-12-01 05:05 UTC",
      closed_by: "the Bank",
      deposits: 3,
      accrued: "1.19",
      month_end: {
        month: "November 2026",
        interest_paid: "36.00",
        interest_paid_to: 3,
        fees: "5.00",
        fees_charged: 1,
        fees_waived: 2,
      },
    },
  ],
};

type Call = { path: string; method: string; body: unknown };

function show(answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      return answer(c) ?? Response.json(days);
    }),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={["/accounts/days"]}>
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

test("the closed days, newest first, with what each month end paid and charged", async () => {
  const calls = show();
  expect(await screen.findByText("1.20")).toBeTruthy();
  expect(calls.some((c) => c.path === "/accounts/api/days")).toBe(true);
  const rows = [...document.querySelectorAll("tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual([
    "2026-12-01 Tue31.20—2026-12-02 05:05 UTC by alice",
    "2026-11-30 Mon31.19November 2026: 36.00 USD interest paid to 3; 5.00 USD in fees from 1, 2 waived2026-12-01 05:05 UTC by the Bank",
  ]);
  expect(document.title).toBe("Days · Bank");
});

test("closing missed days says what it closed", async () => {
  const calls = show((c) =>
    c.method === "POST" ? Response.json({ message: "Closed 2026-12-02.", id: "2026-12-02" }) : undefined,
  );
  await screen.findByText("1.20");
  fireEvent.click(screen.getByRole("button", { name: "Close missed days now" }));
  expect(await screen.findByText("Closed 2026-12-02.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({ path: "/accounts/api/days/close", body: {} });
});

test("none closed yet", async () => {
  show(() => Response.json({ ...days, rows: [] }));
  expect(await screen.findByText("No day has been closed yet.")).toBeTruthy();
});
