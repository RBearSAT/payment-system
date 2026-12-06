import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import { Note } from "./Instructions";
import type { AppHeader } from "../api/generated/AppHeader";
import type { FxQuote } from "../api/generated/FxQuote";
import type { InstructionRow } from "../api/generated/InstructionRow";
import type { Instructions } from "../api/generated/Instructions";

const header: AppHeader = {
  name: "Funds Transfer",
  slug: "transfers",
  base: "/money/transfers",
  description: "",
  nav: [],
  user: "bob",
  is_admin: false,
};

const row: InstructionRow = {
  id: "7",
  kind: "Transfer",
  created: "2026-11-29 10:00",
  submitted_by: "bob",
  from: { account_ref: "ACC-00000012", detail: "Bob · Checking deposit XXXXXX0007" },
  to: { account_ref: "ACC-00000013", detail: "Bob · Savings deposit XXXXXX0008" },
  reference: "rent",
  amount: "100.00",
  currency: "USD",
  rail: "Book",
  status: "pending",
  payment_date: "Tue 1 Dec 2026",
  payment_date_iso: "2026-12-01",
  by_check: false,
  can_cancel: true,
  can_change: true,
  amount_plain: "100.00",
  awaiting_bank: false,
  batch: null,
  fx_note: null,
  failure_reason: null,
};

const list: Instructions = {
  slug: "transfers",
  noun: "Transfer",
  plural: "Transfers",
  mixed: true,
  from_label: "From",
  to_label: "To",
  reference_placeholder: "e.g. rent",
  add_account: { label: "add one", href: "/accounts/external" },
  form_note: "Bills are paid in [Bill Payment](/money/bill-payments/bills).",
  filter: null,
  rows: [row],
  limit: 50,
  from_choices: [{ account_ref: "ACC-00000012", label: "Bob checking · XXXXXX0007", by_check: false }],
  to_choices: [
    { account_ref: "EXT-00000020", label: "Anna · IBAN XXXX1234 · abroad: 25.00 USD fee", by_check: false },
    { account_ref: "BIL-00000030", label: "Water Co · paid by check", by_check: true },
  ],
  earliest: "2026-12-01",
  earliest_check: "2026-12-07",
  latest: "2027-12-01",
};

const quote: FxQuote = {
  quote_id: "q-1",
  amount_minor: "9200",
  currency: "EUR",
  debtor_account: "ACC-00000012",
  creditor_account: "EXT-00000020",
  reference: "gift",
  payment_date: "2026-12-01",
  idempotency_key: "k".repeat(32),
  from: "Bob checking",
  to: "Anna",
  source_currency: "USD",
  target_currency: "EUR",
  send: "100.00",
  fee: "25.00",
  total: "125.00",
  receive: "92.00",
  rate: "0.92",
  mid_rate: "0.925",
  margin: "0.50%",
  rail: "SEPA, through the correspondent bank",
  rail_short: "SEPA",
  expires: "10:02:00",
};

type Call = { path: string; method: string; body: Record<string, string> | undefined };

function show(path: string, answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      return answer(c) ?? Response.json(list);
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

test("the list: its kind, the parties, the note's link, and Cancel", async () => {
  const calls = show("/money/transfers", (c) =>
    c.method === "POST" ? Response.json({ message: "Transfer #7 is now cancelled.", id: "7" }) : undefined,
  );
  expect(await screen.findByText("Bob · Savings deposit XXXXXX0008")).toBeTruthy();
  expect(screen.getByRole("cell", { name: "Transfer" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Bill Payment" }).getAttribute("href")).toBe("/money/bill-payments/bills");
  expect(calls.map((c) => c.path)).toContain("/money/transfers/api/transfers");
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(await screen.findByText("Transfer #7 is now cancelled.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")!.path).toBe("/money/transfers/api/transfers/7/cancel");
});

test("abroad: the quote, then confirming it with the same key", async () => {
  const calls = show("/money/transfers", (c) => {
    if (c.path.endsWith("/confirm"))
      return Response.json({ step: "created", message: "Payment #8 created. It's sent…", id: "8" });
    if (c.method === "POST") return Response.json({ step: "quote", quote, notice: null });
  });
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  fireEvent.change(screen.getByLabelText("Amount"), { target: { value: "100" } });
  fireEvent.change(screen.getByLabelText(/^From/), { target: { value: "ACC-00000012" } });
  fireEvent.change(screen.getByLabelText(/^To/), { target: { value: "EXT-00000020" } });
  fireEvent.click(screen.getByRole("button", { name: "Create transfer" }));
  expect(await screen.findByRole("heading", { name: "Confirm payment abroad" })).toBeTruthy();
  expect(screen.getByText("125.00")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Confirm and pay" }));
  expect(await screen.findByText("Payment #8 created. It's sent…")).toBeTruthy();
  const [made, confirmed] = calls.filter((c) => c.method === "POST");
  expect(made.body).toMatchObject({
    amount: "100",
    currency: "USD",
    creditor_account: "EXT-00000020",
    payment_date: "2026-12-01",
  });
  expect(made.body!.idempotency_key).toMatch(/^[\w-]{16,64}$/);
  expect(confirmed.body).toMatchObject({ quote_id: "q-1", amount_minor: "9200", currency: "EUR", payment_date: "2026-12-01" });
});

test("the payment date: the earliest by default, later by check, typed or picked on a weekday", async () => {
  const calls = show("/money/transfers", (c) =>
    c.method === "POST" ? Response.json({ step: "created", message: "Payment #9 scheduled.", id: "9" }) : undefined,
  );
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  expect(screen.getByRole("cell", { name: "Tue 1 Dec 2026" })).toBeTruthy();
  const date = screen.getByLabelText(/^Payment date/) as HTMLInputElement;
  expect(date.value).toBe("2026-12-01");
  // A biller paid by check: 5 weekdays out at the earliest.
  fireEvent.change(screen.getByLabelText(/^To/), { target: { value: "BIL-00000030" } });
  expect((screen.getByLabelText(/^Payment date/) as HTMLInputElement).value).toBe("2026-12-07");
  // Typed, US style.
  fireEvent.change(screen.getByLabelText(/^Payment date/), { target: { value: "12/9/2026" } });
  expect(screen.queryByText(/pick a Monday/)).toBeNull();
  // The calendar: a weekend can't be picked, a weekday can.
  fireEvent.click(screen.getByRole("button", { name: "Choose a date" }));
  expect((screen.getByRole("button", { name: "2026-12-12" }) as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getByRole("button", { name: "2026-12-04" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "2026-12-10" }));
  expect((screen.getByLabelText(/^Payment date/) as HTMLInputElement).value).toBe("2026-12-10");
  fireEvent.change(screen.getByLabelText("Amount"), { target: { value: "5" } });
  fireEvent.change(screen.getByLabelText(/^From/), { target: { value: "ACC-00000012" } });
  fireEvent.click(screen.getByRole("button", { name: "Create transfer" }));
  expect(await screen.findByText("Payment #9 scheduled.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")!.body).toMatchObject({ payment_date: "2026-12-10" });
});

test("Change: a new amount and date for a pending one, kept under its number", async () => {
  const calls = show("/money/transfers", (c) =>
    c.method === "POST"
      ? Response.json({ message: "Transfer #7 changed: 120.00 USD on Thu 3 Dec 2026.", id: "7" })
      : undefined,
  );
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  fireEvent.click(screen.getByRole("button", { name: "Change" }));
  const amount = screen.getByLabelText(/^New amount/) as HTMLInputElement;
  expect(amount.value).toBe("100.00");
  expect((screen.getByLabelText(/^New payment date/) as HTMLInputElement).value).toBe("2026-12-01");
  fireEvent.change(amount, { target: { value: "120" } });
  fireEvent.change(screen.getByLabelText(/^New payment date/), { target: { value: "2026-12-03" } });
  fireEvent.click(screen.getByRole("button", { name: "Save change" }));
  expect(await screen.findByText("Transfer #7 changed: 120.00 USD on Thu 3 Dec 2026.")).toBeTruthy();
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/money/transfers/api/transfers/7/change");
  expect(post.body).toEqual({ amount: "120", payment_date: "2026-12-03" });
  expect(screen.queryByLabelText(/^New amount/)).toBeNull();
});

test("being sent: no Change or Cancel", async () => {
  show("/money/transfers", (c) =>
    c.method === "GET" && c.path.endsWith("/api/transfers")
      ? Response.json({ ...list, rows: [{ ...row, can_cancel: false, can_change: false }] })
      : undefined,
  );
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  expect(screen.queryByRole("button", { name: "Change" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
});

test("a weekend typed in is flagged", async () => {
  show("/money/transfers");
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  fireEvent.change(screen.getByLabelText(/^Payment date/), { target: { value: "2026-12-05" } });
  expect(screen.getByText(/pick a Monday to Friday/)).toBeTruthy();
});

test("a refusal: the form stays open with what was typed, and why", async () => {
  show("/money/disbursements", (c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "Amount: not a number." },
          { status: 400 },
        )
      : undefined,
  );
  await screen.findByText("Bob · Savings deposit XXXXXX0008");
  fireEvent.change(screen.getByLabelText("Amount"), { target: { value: "lots" } });
  fireEvent.change(screen.getByLabelText(/^From/), { target: { value: "ACC-00000012" } });
  fireEvent.change(screen.getByLabelText(/^To/), { target: { value: "EXT-00000020" } });
  fireEvent.click(screen.getByRole("button", { name: "Create transfer" }));
  expect((await screen.findByText("Amount: not a number.")).className).toBe("form-error");
  expect((screen.getByLabelText("Amount") as HTMLInputElement).value).toBe("lots");
});

test("a note is text and links, never HTML", () => {
  render(
    <Note text={'See [My bills](/money/bill-payments/bills), <b>not bold</b>, [off-site](https://evil.example) and [x](//evil.example).'} />,
  );
  const links = screen.getAllByRole("link");
  expect(links.map((a) => a.getAttribute("href"))).toEqual(["/money/bill-payments/bills"]);
  expect(screen.getByText(/<b>not bold<\/b>/)).toBeTruthy();
  expect(document.querySelector("b")).toBeNull();
});
