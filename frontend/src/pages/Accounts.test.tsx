import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { BankAccounts } from "../api/generated/BankAccounts";
import type { BankRow } from "../api/generated/BankRow";
import type { ProductRow } from "../api/generated/ProductRow";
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
  can_reactivate: false,
  product: "Basic Checking v1",
  terms: "0.00% APY · no monthly fee",
  version_id: "1",
  can_move: true,
  cd: null,
  ...over,
});

const version = (over: Partial<VersionRow>): VersionRow => ({
  id: "1",
  version: 1,
  apy: "0.00%",
  monthly_fee: "",
  fee_waiver: "",
  min_opening: "",
  overdraft: "",
  withdrawals: "",
  term: "",
  penalty: "",
  summary: "0.00% APY · no monthly fee",
  created: "2026-12-04 by system",
  open_accounts: "1",
  form: { apy: "0.00", monthly_fee: "", fee_waiver: "", min_opening: "", overdraft: "", withdrawals: "", term_months: "", penalty_days: "" },
  ...over,
});

const product = (over: Partial<ProductRow>): ProductRow => ({
  id: "1",
  name: "Basic Checking",
  kind: "checking",
  kind_label: "Checking",
  status: "active",
  current: version({}),
  versions: [version({})],
  ...over,
});

const premier = version({
  id: "7",
  version: 2,
  apy: "1.00%",
  min_opening: "100.00",
  summary: "1.00% APY · no monthly fee · opens with 100.00",
});
const products = [
  product({}),
  product({ id: "3", name: "Premier Checking", current: premier, versions: [premier] }),
  product({ id: "2", name: "Basic Savings", kind: "savings", kind_label: "Savings", current: version({ id: "2" }), versions: [version({ id: "2" })] }),
];

const accounts: BankAccounts = {
  admin: true,
  filter: null,
  limit: 50,
  currency: "USD",
  products,
  rows: [
    row({ head: { owner: "bob", count: "2 accounts", totals: "Balance 100.00 USD" } }),
    row({ id: "13", account_ref: "ACC-00000013", name: "Bob card", kind: "Credit card", detail_label: "Expires", detail: "11/2029", limit: "5,000.00", balance: "42.50", is_card: true, product: "", terms: "", version_id: "", can_move: false }),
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

test("opening a deposit: a product, its terms, and the opening deposit", async () => {
  const calls = show("/accounts?new=deposit", (c) =>
    c.method === "POST"
      ? Response.json({ message: "Account ACC-00000015 on Premier Checking v2 opened.", id: "15" })
      : undefined,
  );
  await screen.findAllByText("ACC-00000012");
  const select = screen.getByLabelText("Product") as HTMLSelectElement;
  expect([...select.querySelectorAll("optgroup")].map((g) => g.label)).toEqual(["Checking", "Savings"]);
  expect(screen.getByLabelText(/Opening deposit/).hasAttribute("required")).toBe(false);
  fireEvent.change(select, { target: { value: "3" } });
  expect(screen.getByTestId("product-terms").textContent).toBe(
    "Premier Checking v2: 1.00% APY · no monthly fee · opens with 100.00.",
  );
  expect(screen.getByText("at least 100.00")).toBeTruthy();
  expect(screen.getByLabelText(/Opening deposit/).hasAttribute("required")).toBe(true);
  fireEvent.change(screen.getByLabelText("Holder name"), { target: { value: "Bob" } });
  fireEvent.change(screen.getByLabelText(/Opening deposit/), { target: { value: "250" } });
  fireEvent.change(screen.getByLabelText(/^From/), { target: { value: "EXT-00000003" } });
  expect(screen.getByTestId("product-terms").textContent).toMatch(/pending funding until the money arrives/);
  fireEvent.change(screen.getByLabelText(/Owner/), { target: { value: "bob" } });
  fireEvent.click(screen.getByRole("button", { name: "Open account" }));
  expect(await screen.findByText("Account ACC-00000015 on Premier Checking v2 opened.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/accounts",
    body: {
      kind: "deposit",
      name: "Bob",
      product_id: "3",
      opening_source: "EXT-00000003",
      opening_amount: "250",
      owner: "bob",
    },
  });
});

test("a deposit's product, and moving it to other terms of the same kind", async () => {
  const calls = show("/accounts", (c) =>
    c.method === "POST" ? Response.json({ message: "Account ACC-00000012 is now on Premier Checking v2.", id: "12" }) : undefined,
  );
  const deposit = (await screen.findByText("ACC-00000012", { selector: "a code" })).closest("tr")!;
  expect(within(deposit).getByText("Basic Checking v1").getAttribute("title")).toBe("0.00% APY · no monthly fee");
  const terms = within(deposit).getByLabelText(/Terms/) as HTMLSelectElement;
  // Not the version it's on, and no savings.
  expect([...terms.options].map((o) => o.textContent)).toEqual(["Choose…", "Premier Checking v2 (1.00%)"]);
  fireEvent.change(terms, { target: { value: "7" } });
  fireEvent.click(within(deposit).getByRole("button", { name: "Move" }));
  expect(await screen.findByText("Account ACC-00000012 is now on Premier Checking v2.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/api/accounts/12/product",
    body: { version_id: "7" },
  });
  const card = screen.getByText("ACC-00000013", { selector: "a code" }).closest("tr")!;
  expect(within(card).queryByText("Move to…")).toBeNull();
  expect(within(card).getByText("5,000.00")).toBeTruthy();
});

test("a dormant deposit: the filter, its status, and reactivating it", async () => {
  const dormant = row({ status: "dormant", can_reactivate: true, can_freeze: true, can_unfreeze: false });
  const calls = show("/accounts?status=dormant", (c) =>
    c.method === "POST"
      ? Response.json({ message: "Account ACC-00000012 is active again: it can pay out as before.", id: "12" })
      : c.path.startsWith("/accounts/api/accounts")
        ? Response.json({ ...accounts, filter: "dormant", rows: [dormant] })
        : undefined,
  );
  expect((await screen.findByText("dormant")).className).toBe("status status-dormant");
  expect(screen.getByRole("link", { name: "Dormant" }).getAttribute("aria-current")).toBe("page");
  fireEvent.click(screen.getByRole("button", { name: "Reactivate" }));
  expect(await screen.findByText("Account ACC-00000012 is active again: it can pay out as before.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({ path: "/accounts/api/accounts/12/reactivate", body: {} });
});

test("a deposit waiting for its opening deposit", async () => {
  show("/accounts?status=pending_funding", (c) =>
    c.path.startsWith("/accounts/api/accounts")
      ? Response.json({ ...accounts, filter: "pending_funding", rows: [row({ status: "pending_funding" })] })
      : undefined,
  );
  expect((await screen.findByText("pending funding")).className).toBe("status status-pending_funding");
  expect(screen.getByRole("link", { name: "Pending funding" }).getAttribute("aria-current")).toBe("page");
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

test("a certificate of deposit: its term, what happens at maturity, and closing it early", async () => {
  const cd = row({
    id: "20",
    account_ref: "ACC-00000020",
    name: "Bob CD",
    kind: "Certificate of deposit",
    product: "1-Year CD v1",
    can_move: false,
    owner: "bob",
    cd: {
      started: "2026-12-06",
      matures: "2027-12-06",
      principal: "1,000.00",
      at_maturity: "renew",
      pay_out_to: "",
      at_maturity_label: "Renews for another term",
      grace_through: "",
      can_change: true,
    },
  });
  const calls = show("/accounts", (c) =>
    c.path === "/accounts/api/accounts/20/certificate" && c.method === "GET"
      ? Response.json({ balance: "1,010.00", accrued: "2.00", penalty: "9.00", payout: "1,003.00", penalty_free: "", currency: "USD" })
      : c.method === "POST"
        ? Response.json({ message: "Done.", id: "20" })
        : c.path.startsWith("/accounts/api/accounts")
          ? Response.json({ ...accounts, rows: [row({}), cd] })
          : undefined,
  );
  expect((await screen.findByTestId("cd-term")).textContent).toBe("matures 2027-12-06 · renews for another term");
  // No cash deposit into it, and it isn't moved.
  const cdRow = screen.getByRole("link", { name: "ACC-00000020" }).closest("tr")!;
  expect(within(cdRow).queryByText("Deposit…")).toBeNull();
  expect(within(cdRow).queryByText("Move to…")).toBeNull();

  // Pay out to the owner's checking account at maturity.
  fireEvent.click(within(cdRow).getByText("At maturity…"));
  fireEvent.change(within(cdRow).getByLabelText(/When it matures/), { target: { value: "ACC-00000012" } });
  fireEvent.click(within(cdRow).getByRole("button", { name: "Save" }));
  await screen.findByText("Done.");
  expect(calls.filter((c) => c.method === "POST")[0]).toMatchObject({
    path: "/accounts/api/accounts/20/certificate",
    body: { at_maturity: "pay_out", pay_out_to: "ACC-00000012" },
  });

  // Closing early says what it pays first.
  const close = within(cdRow).getByText("Close early…").closest("details")!;
  close.open = true;
  fireEvent(close, new Event("toggle"));
  expect((await within(cdRow).findByTestId("cd-quote")).textContent).toBe(
    "Pays 1,003.00 USD after a penalty of 9.00 (with 2.00 interest to date).",
  );
  fireEvent.click(within(cdRow).getByRole("button", { name: "Yes, close it" }));
  await screen.findAllByText("Done.");
  expect(calls.filter((c) => c.method === "POST")[1]).toMatchObject({
    path: "/accounts/api/accounts/20/certificate/close",
    body: { pay_to: "ACC-00000012" },
  });
});
