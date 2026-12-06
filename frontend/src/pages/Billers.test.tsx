import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Directory } from "../api/generated/Directory";
import type { DirectoryBiller } from "../api/generated/DirectoryBiller";

const header = (admin: boolean): AppHeader => ({
  name: "Bill Payment",
  slug: "bill-payments",
  base: "/money/bill-payments",
  description: "",
  nav: [],
  user: admin ? "alice" : "bob",
  is_admin: admin,
});

const biller = (over: Partial<DirectoryBiller>): DirectoryBiller => ({
  id: "3",
  name: "City Power",
  category: "Utility",
  category_value: "utility",
  address: "1 Main St, Boise, ID 83702",
  line1: "1 Main St",
  line2: "",
  city: "Boise",
  state: "ID",
  postal_code: "83702",
  paid_by: "electronically (ACH)",
  electronic: true,
  retired: false,
  bank: "Routing 021000021 · Checking · XXXXXX0001",
  added_by: "",
  duplicate_of: null,
  ...over,
});

const choices = {
  categories: [
    { value: "utility", label: "Utility" },
    { value: "credit_card", label: "Credit card" },
  ],
  account_types: [
    { value: "checking", label: "Checking" },
    { value: "savings", label: "Savings" },
  ],
};

const forUser: Directory = {
  admin: false,
  q: "",
  searched: false,
  reviewing: false,
  status: "",
  rows: [],
  mine: [biller({ id: "9", name: "Corner Water", electronic: false, paid_by: "by check", bank: "" })],
  ...choices,
};

const forAdmin: Directory = {
  ...forUser,
  admin: true,
  status: "review",
  reviewing: true,
  mine: [],
  rows: [biller({ id: "9", name: "City Powr", electronic: false, paid_by: "by check", bank: "", added_by: "bob", duplicate_of: "3" })],
};

type Call = { path: string; method: string; body: unknown };

function show(path: string, admin: boolean, answer: (c: Call) => Response | undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header(admin));
      return answer(c) ?? Response.json(admin ? forAdmin : forUser);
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

test("a user: their billers waiting for review, no directory list, no bank details in the form", async () => {
  show("/money/bill-payments/billers", false, () => undefined);
  expect(await screen.findByText("Your billers waiting for review")).toBeTruthy();
  expect(screen.getByText("Corner Water")).toBeTruthy();
  expect(screen.getByRole("link", { name: "Add a bill" }).getAttribute("href")).toBe(
    "/money/bill-payments/bills?biller=9#open",
  );
  expect(screen.queryByText("Bank details", { exact: false, selector: "legend" })).toBeNull();
  expect(screen.queryByRole("navigation", { name: "Filter by status" })).toBeNull();
});

test("a user adds a biller: its address, then what the Broker says", async () => {
  const calls = show("/money/bill-payments/billers", false, (c) =>
    c.method === "POST" ? Response.json({ message: "Corner Gas is added for you only, paid by check.", id: "10" }) : undefined,
  );
  await screen.findByText("Corner Water");
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Corner Gas" } });
  fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "utility" } });
  fireEvent.change(screen.getByLabelText(/Street address/), { target: { value: "PO Box 1" } });
  fireEvent.change(screen.getByLabelText("City"), { target: { value: "Boise" } });
  fireEvent.change(screen.getByLabelText("State"), { target: { value: "ID" } });
  fireEvent.change(screen.getByLabelText("ZIP code"), { target: { value: "83702" } });
  fireEvent.click(screen.getByRole("button", { name: "Add biller" }));
  expect(await screen.findByText("Corner Gas is added for you only, paid by check.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/money/bill-payments/api/billers",
    body: { name: "Corner Gas", category: "utility", line1: "PO Box 1", city: "Boise", state: "ID", postal_code: "83702" },
  });
});

test("an admin's review list: who added it, the likely copy, merge into it", async () => {
  const calls = show("/money/bill-payments/billers?status=review", true, (c) =>
    c.method === "POST"
      ? Response.json({ message: "Merged into City Power (biller 3): its bills are paid electronically (ACH) from now on.", id: "3" })
      : undefined,
  );
  expect(await screen.findByText("likely a copy of biller 3")).toBeTruthy();
  expect(calls.map((c) => c.path)).toContain("/money/bill-payments/api/directory?q=&status=review");
  const row = screen.getByText("City Powr").closest("tr")!;
  expect(within(row).getByText("bob")).toBeTruthy();
  expect((within(row).getByLabelText(/Shared biller #/) as HTMLInputElement).value).toBe("3");
  fireEvent.click(within(row).getByRole("button", { name: "Merge" }));
  expect(await screen.findByText(/Merged into City Power/)).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/money/bill-payments/api/billers/9/merge",
    body: { into: "3" },
  });
});

test("a refused clear says why, naming the biller", async () => {
  show("/money/bill-payments/billers?status=review", true, (c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "Biller 9: That routing number's check digit is wrong." },
          { status: 400 },
        )
      : undefined,
  );
  const row = (await screen.findByText("City Powr")).closest("tr")!;
  fireEvent.change(within(row).getAllByLabelText(/Routing number/)[0], { target: { value: "021000022" } });
  fireEvent.change(within(row).getAllByLabelText(/Account number/)[0], { target: { value: "12345" } });
  fireEvent.change(within(row).getAllByLabelText(/Account type/)[0], { target: { value: "checking" } });
  fireEvent.click(within(row).getByRole("button", { name: "Clear and share" }));
  const n = await screen.findByText("Biller 9: That routing number's check digit is wrong.");
  expect(n.className).toBe("notice error");
});
