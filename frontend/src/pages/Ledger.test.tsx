import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { CustomersView } from "../api/generated/CustomersView";
import type { LedgerView } from "../api/generated/LedgerView";
import type { LinesView } from "../api/generated/LinesView";

const header: AppHeader = {
  name: "Money",
  slug: "money",
  base: "/money",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const now: LedgerView = {
  as_of: "",
  as_of_label: "Now",
  latest_day: "2026-12-04",
  day_closed: true,
  blocks: [
    {
      currency: "USD",
      rows: [
        { account: "GL:cash", label: "Cash", is_customers: false, accounts: "1", lines: "3", debit: "10,000.00", credit: "" },
        { account: "GL:interest-expense", label: "Interest expense", is_customers: false, accounts: "1", lines: "1", debit: "0.41", credit: "" },
        { account: "deposits", label: "Customer deposits", is_customers: true, accounts: "2", lines: "4", debit: "", credit: "10,000.41" },
      ],
      total_debit: "10,000.41",
      total_credit: "10,000.41",
      balanced: true,
    },
    {
      currency: "GBP",
      rows: [
        { account: "GL:nostro:gbp", label: "Nostro: GBP", is_customers: false, accounts: "1", lines: "1", debit: "78.21", credit: "" },
        { account: "GL:fx-conversion", label: "FX conversion", is_customers: false, accounts: "1", lines: "1", debit: "", credit: "78.21" },
      ],
      total_debit: "78.21",
      total_credit: "78.21",
      balanced: true,
    },
  ],
};

const lines: LinesView = {
  account: "GL:cash",
  label: "Cash",
  from: "",
  to: "",
  balances: ["10,000.00 USD debit"],
  rows: [
    {
      line_id: "9",
      entry_id: "5",
      at: "2026-11-29 14:03:12",
      kind: "Cash deposit",
      memo: "till",
      instruction_id: null,
      currency: "USD",
      debit: "10,000.00",
      credit: "",
      others: [{ account: "ACC-00000012", label: "ACC-00000012", is_gl: false }],
    },
  ],
  next_before: "9",
};

const customers: CustomersView = {
  kind: "deposits",
  label: "Customer deposits",
  as_of: "",
  rows: [
    { id: "12", account_ref: "ACC-00000012", name: "Alice checking", owner: "alice", status: "active", debit: "", credit: "10,000.41" },
  ],
};

function show(path: string, answer: (url: URL) => Response) {
  const fetchMock = vi.fn(async (p: string) =>
    p === "/money/api/app" ? Response.json(header) : answer(new URL(p, "http://bank.localhost")),
  );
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

function money(url: URL) {
  switch (url.pathname) {
    case "/money/api/ledger":
      return url.searchParams.get("as_of")
        ? Response.json({ ...now, as_of: "2026-11-30", as_of_label: "End of November 30, 2026", day_closed: false })
        : Response.json(now);
    case "/money/api/ledger/lines":
      return Response.json(lines);
    case "/money/api/ledger/customers":
      return Response.json(customers);
  }
  return new Response("no", { status: 404 });
}

test("the trial balance: a block per currency, debits and credits, each balanced", async () => {
  show("/money/ledger", money);
  const usd = await screen.findByRole("region", { name: "USD trial balance" });
  const rows = [...usd.querySelectorAll("tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual([
    "Cash GL:cash1310,000.00",
    "Interest expense GL:interest-expense110.41",
    "Customer deposits2410,000.41",
  ]);
  expect(usd.querySelector("tfoot")!.textContent).toBe("Total balanced10,000.4110,000.41");
  expect(screen.getByRole("region", { name: "GBP trial balance" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Cash" }).getAttribute("href")).toBe("/money/ledger?account=GL%3Acash");
  expect(screen.getByRole("link", { name: "Customer deposits" }).getAttribute("href")).toBe(
    "/money/ledger?customers=deposits",
  );
  expect(screen.getByText("Now")).toBeTruthy();
  expect(document.title).toBe("Ledger · Money · Bank");
});

test("as of a past day: says so, and that the day isn't closed yet", async () => {
  const fetchMock = show("/money/ledger", money);
  await screen.findByText("Now");
  const input = screen.getByLabelText(/As of the end of/) as HTMLInputElement;
  expect(input.max).toBe("2026-12-04");
  fireEvent.change(input, { target: { value: "2026-11-30" } });
  fireEvent.click(screen.getByRole("button", { name: "Show" }));
  expect(await screen.findByText("End of November 30, 2026")).toBeTruthy();
  expect(screen.getByText(/that day isn't closed yet/)).toBeTruthy();
  expect(fetchMock).toHaveBeenCalledWith("/money/api/ledger?as_of=2026-11-30", expect.anything());
  expect(screen.getByRole("link", { name: "Cash" }).getAttribute("href")).toBe(
    "/money/ledger?account=GL%3Acash&to=2026-11-30",
  );
});

test("a GL account's lines, with what they were against and the next page", async () => {
  const fetchMock = show("/money/ledger?account=GL%3Acash", money);
  expect(await screen.findByText("10,000.00 USD debit")).toBeTruthy();
  expect(fetchMock).toHaveBeenCalledWith("/money/api/ledger/lines?account=GL%3Acash", expect.anything());
  const rows = [...document.querySelectorAll("tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual(["2026-11-29 14:03:12#5Cash deposit · tillACC-0000001210,000.00 USD"]);
  expect(screen.getByRole("link", { name: /Older lines/ }).getAttribute("href")).toBe(
    "/money/ledger?account=GL%3Acash&before=9",
  );
});

test("the customer deposits behind a row, each linking to its statement", async () => {
  show("/money/ledger?customers=deposits", money);
  expect(await screen.findByRole("heading", { name: "Customer deposits" })).toBeTruthy();
  expect(screen.getByText("ACC-00000012").closest("a")!.getAttribute("href")).toBe("/accounts/accounts/12");
  expect(screen.getByText("10,000.41")).toBeTruthy();
});

test("an account it won't show: the error, and the way back", async () => {
  show("/money/ledger?account=nope", () =>
    Response.json({ error: "bad_request", title: "Can't do that", message: "That isn't a GL account (as GL:cash)." }, { status: 400 }),
  );
  expect(await screen.findByText("That isn't a GL account (as GL:cash).")).toBeTruthy();
  expect(screen.getAllByRole("link", { name: /Trial balance|trial balance/ }).length).toBeGreaterThan(0);
});
