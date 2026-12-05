import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { MonthList } from "../api/generated/MonthList";
import type { MonthView } from "../api/generated/MonthView";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "alice",
  is_admin: false,
};

const view: MonthView = {
  bank: "Mock National Bank",
  motto: "Trusted since never",
  account_ref: "ACC-000012",
  name: "Alice checking",
  kind: "Checking deposit",
  number: "XXXXXX0007",
  currency: "USD",
  product: "Basic Checking v1: 0.50% APY · no monthly fee",
  is_card: false,
  month: "2026-11",
  label: "November 2026",
  period: "November 1 to November 30, 2026",
  is_final: true,
  status: "Final statement",
  summary: [
    { label: "Opening balance", amount: "0.00", total: false },
    { label: "Money in", amount: "10,000.41", total: false },
    { label: "Money out", amount: "-12.50", total: false },
    { label: "Closing balance", amount: "9,987.91", total: true },
  ],
  notes: [
    "Interest: 0.41 earned over 2 days at 0.50% APY, on an average daily balance of 9,990.00 (lowest 9,987.50); 0.41 paid on November 30, 2026.",
  ],
  lines: [
    { date: "Nov 28", what: "Cash deposit", instruction_id: null, amount: "10,000.00", is_credit: true, balance: "10,000.00" },
    { date: "Nov 29", what: "Payment out", instruction_id: "41", amount: "-12.50", is_credit: false, balance: "9,987.50" },
    { date: "Nov 30", what: "Interest", instruction_id: null, amount: "0.41", is_credit: true, balance: "9,987.91" },
  ],
  truncated: false,
  generated: "2026-12-05",
  pdf_name: "MNB-ACC-000012-2026-11.pdf",
};

const months: MonthList = {
  account_ref: "ACC-000012",
  name: "Alice checking",
  months: [
    { month: "2026-12", label: "December 2026", is_final: false },
    { month: "2026-11", label: "November 2026", is_final: true },
  ],
};

function show(path: string, answer: (p: string) => Response) {
  const fetchMock = vi.fn(async (p: string) => (p === "/accounts/api/app" ? Response.json(header) : answer(p)));
  vi.stubGlobal("fetch", fetchMock);
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={[path]}>
        <App />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  return fetchMock;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const answers = (p: string) =>
  p === "/accounts/api/accounts/12/statements"
    ? Response.json(months)
    : p === "/accounts/api/accounts/12/statements/2026-11"
      ? Response.json(view)
      : new Response("no", { status: 404 });

test("a month's statement on the bank's letterhead", async () => {
  show("/accounts/accounts/12/statements/2026-11", answers);
  expect(await screen.findByRole("heading", { name: "November 2026" })).toBeTruthy();
  expect(screen.getByText("Trusted since never")).toBeTruthy();
  expect(screen.getByText("Final statement").className).toBe("final");
  expect(screen.getByText("November 1 to November 30, 2026")).toBeTruthy();
  const summary = [...document.querySelectorAll(".sheet-summary tr")].map((r) => [r.textContent, r.className]);
  expect(summary).toEqual([
    ["Opening balance0.00", ""],
    ["Money in10,000.41", ""],
    ["Money out-12.50", ""],
    ["Closing balance9,987.91", "total"],
  ]);
  expect(screen.getByText(/^Interest: 0\.41 earned/)).toBeTruthy();
  const rows = [...document.querySelectorAll(".sheet-lines tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual([
    "Nov 28Cash deposit+10,000.0010,000.00",
    "Nov 29Payment out #41-12.509,987.50",
    "Nov 30Interest+0.419,987.91",
  ]);
  expect(screen.getByText("Balance")).toBeTruthy();
  const pdf = screen.getByText("Download PDF");
  expect(pdf.getAttribute("href")).toBe("/accounts/api/accounts/12/statements/2026-11/pdf");
  expect(pdf.getAttribute("download")).toBe("MNB-ACC-000012-2026-11.pdf");
  // Both logos are there: the web one on screen, the print one when printed.
  expect(document.querySelectorAll(".sheet-brand svg.logo-web").length).toBe(1);
  expect(document.querySelectorAll(".sheet-brand svg.logo-print").length).toBe(1);
  expect(document.title).toBe("ACC-000012 November 2026 · Bank");
});

test("the month picker lists every month, the current one marked to date", async () => {
  show("/accounts/accounts/12/statements/2026-11", answers);
  const select = (await screen.findByRole("combobox")) as HTMLSelectElement;
  expect(select.value).toBe("2026-11");
  expect([...select.options].map((o) => o.textContent)).toEqual(["December 2026 (to date)", "November 2026"]);
});

test("a card's statement says what's owed", async () => {
  const card: MonthView = {
    ...view,
    kind: "Credit card",
    is_card: true,
    product: "",
    is_final: false,
    status: "Month to date, through December 5, 2026: not final",
    notes: [],
    summary: [
      { label: "Owed at the start", amount: "0.00", total: false },
      { label: "Purchases and charges", amount: "40.00", total: false },
      { label: "Payments and credits", amount: "0.00", total: false },
      { label: "Owed at the end", amount: "40.00", total: true },
    ],
    lines: [{ date: "Dec 02", what: "Bill payment", instruction_id: "7", amount: "40.00", is_credit: false, balance: "40.00" }],
  };
  show("/accounts/accounts/12/statements/2026-11", (p) =>
    p.endsWith("/statements") ? Response.json(months) : Response.json(card),
  );
  expect(await screen.findByText("Owed")).toBeTruthy();
  expect(screen.getByText(/not final/).className).toBe("not-final");
  expect(document.querySelector(".sheet-notes")).toBeNull();
});

test("a month it can't show", async () => {
  show("/accounts/accounts/12/statements/2031-01", (p) =>
    p.endsWith("/statements") ? Response.json(months) : Response.json({ error: "not_found", title: "Not found", message: "No statement for that month." }, { status: 404 }),
  );
  expect(await screen.findByText("No statement for that month.")).toBeTruthy();
  expect(screen.queryByText("Download PDF")).toBeNull();
});
