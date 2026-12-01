import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { BankAccounts } from "../api/generated/BankAccounts";
import type { BankRow } from "../api/generated/BankRow";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const row = (over: Partial<BankRow>): BankRow => ({
  head: null,
  id: "12",
  account_ref: "ACC-00000012",
  name: "Bob checking",
  kind: "Checking deposit",
  detail_label: "Routing",
  detail: "091000019",
  number: "XXXXXX0007",
  limit: "",
  balance: "100.00",
  available: "",
  is_card: false,
  currency: "USD",
  status: "active",
  opened: "2026-11-29",
  owner: "bob",
  can_freeze: true,
  can_unfreeze: false,
  can_close: true,
  ...over,
});

const accounts: BankAccounts = {
  admin: true,
  filter: null,
  limit: 50,
  currency: "USD",
  rows: [
    row({ head: { owner: "bob", count: "2 accounts", totals: "Balance 100.00 USD" } }),
    row({ id: "13", account_ref: "ACC-00000013", name: "Bob card", kind: "Credit card", detail_label: "Expires", detail: "11/2029", limit: "5,000.00", balance: "42.50", is_card: true }),
  ],
};

type Call = { path: string; method: string; body: unknown };

function show(path: string, answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      return answer(c) ?? Response.json(accounts);
    }),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={[path]}>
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

test("an admin's list: owner groups, the statement link, a deposit's and a card's actions", async () => {
  show("/accounts");
  const ref = await screen.findByText("ACC-00000012", { selector: "a code" });
  expect(ref.closest("a")!.getAttribute("href")).toBe("/accounts/accounts/12");
  expect(document.querySelector("tr.owner-group")!.textContent).toBe("bob · 2 accounts · Balance 100.00 USD");
  const deposit = ref.closest("tr")!;
  expect(within(deposit).getByText("Deposit…")).toBeTruthy();
  const card = screen.getByText("ACC-00000013", { selector: "a code" }).closest("tr")!;
  expect(within(card).getByText("Charge…")).toBeTruthy();
  expect(within(card).getByText("owed")).toBeTruthy();
});

test("opening a credit card: its limit, then the notice", async () => {
  const calls = show("/accounts?new=credit_card", (c) =>
    c.method === "POST" ? Response.json({ message: "Account ACC-00000014 opened.", id: "14" }) : undefined,
  );
  await screen.findAllByText("ACC-00000012");
  fireEvent.change(screen.getByLabelText("Holder name"), { target: { value: "Bob" } });
  fireEvent.change(screen.getByLabelText(/Credit limit/), { target: { value: "2,000.00" } });
  fireEvent.change(screen.getByLabelText(/Owner/), { target: { value: "bob" } });
  fireEvent.click(screen.getByRole("button", { name: "Open account" }));
  expect(await screen.findByText("Account ACC-00000014 opened.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/accounts",
    body: { kind: "credit_card", name: "Bob", credit_limit: "2,000.00", owner: "bob" },
  });
});

test("a cash deposit: what's posted, and a refusal says why", async () => {
  let refuse = false;
  const calls = show("/accounts", (c) => {
    if (c.method !== "POST") return undefined;
    return refuse
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "Amount: not a number." },
          { status: 400 },
        )
      : Response.json({ message: "Deposit posted: ACC-00000012 now holds 600.00 USD.", id: "12" });
  });
  const deposit = (await screen.findByText("ACC-00000012", { selector: "a code" })).closest("tr")!;
  fireEvent.change(within(deposit).getByLabelText(/Cash/), { target: { value: "500.00" } });
  fireEvent.click(within(deposit).getByRole("button", { name: "Deposit" }));
  expect(await screen.findByText("Deposit posted: ACC-00000012 now holds 600.00 USD.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/accounts/12/deposit",
    body: { amount: "500.00", text: "" },
  });
  refuse = true;
  fireEvent.change(within(deposit).getByLabelText(/Cash/), { target: { value: "lots" } });
  fireEvent.click(within(deposit).getByRole("button", { name: "Deposit" }));
  expect((await screen.findByText("Amount: not a number.")).className).toBe("notice error");
});

test("a user sees their accounts but can't open one, and is pointed to External accounts", async () => {
  show("/accounts", (c) =>
    c.path.startsWith("/accounts/api/accounts") ? Response.json({ ...accounts, admin: false }) : undefined,
  );
  expect(await screen.findByText("ACC-00000012", { selector: "a code" })).toBeTruthy();
  expect(screen.queryByText("+ Open account")).toBeNull();
  expect(screen.getByRole("link", { name: "External accounts" }).getAttribute("href")).toBe("/accounts/external");
});
