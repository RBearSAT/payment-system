import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Statement } from "../api/generated/Statement";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const statement: Statement = {
  account: {
    account_ref: "ACC-000012",
    name: "Alice checking",
    kind: "Checking deposit",
    number: "XXXXXX0007",
    status: "active",
    balance_label: "Balance",
    balance: "9,987.50",
    currency: "USD",
    available: "9,900.00",
    limit: "",
    product: "Basic Checking v1",
    terms: "0.00% APY · no monthly fee",
    interest: "",
  },
  lines: [
    { at: "2026-11-29 14:03", what: "Payment out", instruction_id: "41", amount: "-12.50", is_credit: false, balance: "9,987.50" },
    { at: "2026-11-29 09:00", what: "Cash deposit", instruction_id: null, amount: "10,000.00", is_credit: true, balance: "10,000.00" },
  ],
  limit: 100,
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

test("the account, its balance and its lines, newest first", async () => {
  const fetchMock = show("/accounts/accounts/12", () => Response.json(statement));
  expect(await screen.findByText("ACC-000012")).toBeTruthy();
  expect(fetchMock).toHaveBeenCalledWith("/accounts/api/accounts/12", expect.anything());
  expect(screen.getByText("XXXXXX0007")).toBeTruthy();
  expect(screen.getByText(/available 9,900\.00/)).toBeTruthy();
  expect(screen.getByText("Basic Checking v1").parentElement!.textContent).toBe(
    "On Basic Checking v1: 0.00% APY · no monthly fee",
  );
  const rows = [...document.querySelectorAll("tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual([
    "2026-11-29 14:03Payment out #41-12.509,987.50",
    "2026-11-29 09:00Cash deposit+10,000.0010,000.00",
  ]);
  expect(screen.getByText("Balance after")).toBeTruthy();
  expect(screen.queryByText(/Showing the latest/)).toBeNull();
  expect(screen.queryByText(/^Interest:/)).toBeNull();
  expect(document.title).toBe("ACC-000012 · Bank");
});

test("interest earned and not yet paid", async () => {
  const interest = "1.23 earned 2026-12-01 through 2026-12-04, paid at the end of the month";
  show("/accounts/accounts/12", () => Response.json({ ...statement, account: { ...statement.account, interest } }));
  expect(await screen.findByText(`Interest: ${interest}.`)).toBeTruthy();
});

test("nothing posted yet", async () => {
  show("/accounts/accounts/12", () => Response.json({ ...statement, lines: [] }));
  expect(await screen.findByText("Nothing posted to it yet.")).toBeTruthy();
});

test("its monthly statements, each as a page and a PDF", async () => {
  const months = {
    account_ref: "ACC-000012",
    name: "Alice checking",
    months: [
      { month: "2026-12", label: "December 2026", is_final: false },
      { month: "2026-11", label: "November 2026", is_final: true },
    ],
  };
  show("/accounts/accounts/12", (p) =>
    p === "/accounts/api/accounts/12/statements" ? Response.json(months) : Response.json(statement),
  );
  const card = await screen.findByRole("region", { name: "Monthly statements" });
  const links = [...card.querySelectorAll("a")].map((a) => [a.textContent, a.getAttribute("href")]);
  expect(links).toEqual([
    ["December 2026", "/accounts/accounts/12/statements/2026-12"],
    ["PDF", "/accounts/api/accounts/12/statements/2026-12/pdf"],
    ["November 2026", "/accounts/accounts/12/statements/2026-11"],
    ["PDF", "/accounts/api/accounts/12/statements/2026-11/pdf"],
  ]);
  expect(card.textContent).toContain("December 2026 (to date)");
  expect(card.textContent).not.toContain("November 2026 (to date)");
});

test("an account that isn't there: the error, and the way back", async () => {
  show("/accounts/accounts/999", () =>
    Response.json({ error: "not_found", title: "Not found", message: "No such account." }, { status: 404 }),
  );
  expect(await screen.findByText("No such account.")).toBeTruthy();
  expect(screen.getByRole("heading", { name: /^Not found/ })).toBeTruthy();
  expect(screen.getAllByRole("link", { name: /Accounts/ }).length).toBeGreaterThan(0);
});

test("a dormant deposit says so, and its owner can reactivate it", async () => {
  const dormant = { ...statement, account: { ...statement.account, status: "dormant" } };
  const fetchMock = show("/accounts/accounts/12", (p) =>
    p === "/accounts/api/accounts/12/reactivate" ? Response.json({ message: "ok", id: "12" }) : Response.json(dormant),
  );
  const card = await screen.findByRole("region", { name: "Dormant" });
  expect(card.textContent).toContain("nobody has used it for 12 months");
  fireEvent.click(screen.getByRole("button", { name: "Reactivate it" }));
  await waitFor(() =>
    expect(fetchMock).toHaveBeenCalledWith(
      "/accounts/api/accounts/12/reactivate",
      expect.objectContaining({ method: "POST" }),
    ),
  );
});
