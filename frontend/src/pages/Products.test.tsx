import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Products } from "../api/generated/Products";
import type { VersionRow } from "../api/generated/VersionRow";

const header: AppHeader = {
  name: "Account Management",
  slug: "accounts",
  base: "/accounts",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const v1: VersionRow = {
  id: "2",
  version: 1,
  apy: "0.50%",
  monthly_fee: "",
  fee_waiver: "",
  min_opening: "",
  overdraft: "",
  withdrawals: "6",
  summary: "0.50% APY · no monthly fee · 6 withdrawals a month",
  created: "2026-12-04 by system",
  open_accounts: "3",
  form: { apy: "0.50", monthly_fee: "", fee_waiver: "", min_opening: "", overdraft: "", withdrawals: "6" },
};
const v2: VersionRow = {
  ...v1,
  id: "5",
  version: 2,
  apy: "4.25%",
  min_opening: "100.00",
  summary: "4.25% APY · no monthly fee · opens with 100.00 · 6 withdrawals a month",
  created: "2026-12-05 by alice",
  open_accounts: "0",
  form: { ...v1.form, apy: "4.25", min_opening: "100.00" },
};

const products: Products = {
  admin: true,
  filter: null,
  currency: "USD",
  rows: [
    {
      id: "2",
      name: "Basic Savings",
      kind: "savings",
      kind_label: "Savings",
      status: "active",
      current: v2,
      versions: [v2, v1],
    },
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
      return answer(c) ?? Response.json(products);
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

test("an admin's catalog: the current terms and every version with its accounts", async () => {
  const calls = show("/accounts/products");
  const card = await screen.findByRole("region", { name: "Basic Savings" });
  expect(calls.some((c) => c.path === "/accounts/api/products")).toBe(true);
  expect(within(card).getByText(/4\.25% APY · no monthly fee · opens with 100\.00/)).toBeTruthy();
  const rows = [...card.querySelectorAll("tbody tr")].map((r) => r.textContent);
  expect(rows).toEqual([
    "v24.25%——100.00—62026-12-05 by alice0",
    "v10.50%————62026-12-04 by system3",
  ]);
  expect(document.title).toBe("Products · Bank");
});

test("adding a product sends the form's text", async () => {
  const calls = show("/accounts/products", (c) =>
    c.method === "POST" ? Response.json({ message: "Gold Checking added: 1.00% APY.", id: "9" }) : undefined,
  );
  await screen.findByRole("region", { name: "Basic Savings" });
  const form = screen.getByText("+ Add product").closest("details")!;
  fireEvent.change(within(form).getByLabelText("Name"), { target: { value: "Gold Checking" } });
  fireEvent.change(within(form).getByLabelText(/^APY/), { target: { value: "1.00" } });
  fireEvent.change(within(form).getByLabelText(/^Overdraft limit/), { target: { value: "500" } });
  fireEvent.click(within(form).getByRole("button", { name: "Add product" }));
  expect(await screen.findByText("Gold Checking added: 1.00% APY.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/products",
    body: { name: "Gold Checking", kind: "checking", apy: "1.00", overdraft: "500", withdrawals: "" },
  });
});

test("new terms start from the current ones; a refusal says why", async () => {
  const calls = show("/accounts/products", (c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "A savings product can't have an overdraft." },
          { status: 400 },
        )
      : undefined,
  );
  const card = await screen.findByRole("region", { name: "Basic Savings" });
  expect((within(card).getByLabelText(/^APY/) as HTMLInputElement).value).toBe("4.25");
  fireEvent.change(within(card).getByLabelText(/^Overdraft limit/), { target: { value: "50" } });
  fireEvent.click(within(card).getByRole("button", { name: "Add v3" }));
  expect(await within(card).findByText("A savings product can't have an overdraft.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/products/2/versions",
    body: { apy: "4.25", min_opening: "100.00", overdraft: "50", withdrawals: "6" },
  });
});

test("retiring takes a second click; a retired product is offered again", async () => {
  const calls = show("/accounts/products", (c) =>
    c.method === "POST" ? Response.json({ message: "Basic Savings is retired.", id: "2" }) : undefined,
  );
  const card = await screen.findByRole("region", { name: "Basic Savings" });
  fireEvent.click(within(card).getByRole("button", { name: "Yes, retire" }));
  expect(await screen.findByText("Basic Savings is retired.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/products/2/status",
    body: { status: "retired" },
  });
  cleanup();
  show("/accounts/products", (c) =>
    c.method === "GET" && c.path.startsWith("/accounts/api/products")
      ? Response.json({ ...products, rows: [{ ...products.rows[0], status: "retired" }] })
      : undefined,
  );
  const retired = await screen.findByRole("region", { name: "Basic Savings" });
  expect(within(retired).getByRole("button", { name: "Offer again" })).toBeTruthy();
});

test("a user sees what's offered, without versions or actions", async () => {
  show("/accounts/products", () =>
    Response.json({ ...products, admin: false, rows: [{ ...products.rows[0], versions: [] }] }),
  );
  const card = await screen.findByRole("region", { name: "Basic Savings" });
  expect(within(card).getByText(/4\.25% APY/)).toBeTruthy();
  expect(card.querySelector("table")).toBeNull();
  expect(screen.queryByText("+ Add product")).toBeNull();
  expect(within(card).queryByText("Retire…")).toBeNull();
});
