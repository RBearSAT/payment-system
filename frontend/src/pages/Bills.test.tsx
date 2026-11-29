import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Bills } from "../api/generated/Bills";
import type { BillerHit } from "../api/generated/BillerHit";

const header: AppHeader = {
  name: "Bill Payment",
  slug: "bill-payments",
  base: "/money/bill-payments",
  description: "",
  nav: [],
  user: "bob",
  is_admin: false,
};

const bills: Bills = {
  admin: false,
  filter: null,
  limit: 50,
  rows: [
    {
      head: null,
      id: "7",
      account_ref: "BIL-00000007",
      nickname: "Electric",
      biller: "Boise Power",
      number: "XXXX2345",
      status: "active",
      opened: "2026-11-29",
      owner: "bob",
      can_freeze: false,
      can_unfreeze: false,
      can_close: false,
    },
  ],
};

const power: BillerHit = {
  id: "3",
  name: "Boise Power",
  category: "Utility",
  address: "1 Main St, Boise, ID 83702",
  city: "Boise, ID",
  paid_by: "electronically (ACH)",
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
      return answer(c) ?? Response.json(bills);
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

test("a user's bills: masked, no admin actions, no owner field", async () => {
  show("/money/bill-payments/bills");
  expect(await screen.findByText("BIL-00000007")).toBeTruthy();
  expect(screen.getByRole("heading", { name: "My bills" })).toBeTruthy();
  expect(screen.getByText("XXXX2345")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Freeze" })).toBeNull();
  expect(screen.queryByText("Give to…")).toBeNull();
});

test("search, choose, add: then the notice, the list again, and the search back", async () => {
  const calls = show("/money/bill-payments/bills?add=1", (c) => {
    if (c.path.includes("/api/billers?q=")) return Response.json([power]);
    if (c.path.endsWith("/api/billers/3")) return Response.json(power);
    if (c.method === "POST") return Response.json({ message: "Bill BIL-00000008 opened.", id: "8" });
    return undefined;
  });
  fireEvent.change(await screen.findByLabelText(/Biller/), { target: { value: "pow" } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  fireEvent.click(await screen.findByRole("link", { name: "Choose" }));
  expect(await screen.findByText("choose another")).toBeTruthy();
  fireEvent.change(screen.getByLabelText(/Your account number/), { target: { value: "55012345" } });
  fireEvent.change(screen.getByLabelText(/Nickname/), { target: { value: "Lights" } });
  fireEvent.click(screen.getByRole("button", { name: "Add bill" }));
  expect(await screen.findByText("Bill BIL-00000008 opened.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/money/bill-payments/api/bills",
    body: { biller_id: 3, customer_number: "55012345", nickname: "Lights", owner: "" },
  });
  expect(calls.find((c) => c.path.includes("billers?q="))!.path).toBe("/money/bill-payments/api/billers?q=pow");
  expect(await screen.findByRole("button", { name: "Search" })).toBeTruthy();
});

test("a refused bill: the reason, the number cleared, the nickname kept", async () => {
  show("/money/bill-payments/bills?biller=3", (c) => {
    if (c.path.endsWith("/api/billers/3")) return Response.json(power);
    if (c.method === "POST")
      return Response.json(
        { error: "bad_request", title: "Can't do that", message: "That account number is too short." },
        { status: 400 },
      );
    return undefined;
  });
  fireEvent.change(await screen.findByLabelText(/Your account number/), { target: { value: "1" } });
  fireEvent.change(screen.getByLabelText(/Nickname/), { target: { value: "Lights" } });
  fireEvent.click(screen.getByRole("button", { name: "Add bill" }));
  expect(await screen.findByText("That account number is too short.")).toBeTruthy();
  expect((screen.getByLabelText(/Your account number/) as HTMLInputElement).value).toBe("");
  expect((screen.getByLabelText(/Nickname/) as HTMLInputElement).value).toBe("Lights");
  expect(screen.getByText(/please re-type it/)).toBeTruthy();
});

test("a search too short: the Broker's reason", async () => {
  show("/money/bill-payments/bills?q=p", (c) =>
    c.path.includes("billers?q=")
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "Type at least 2 characters." },
          { status: 400 },
        )
      : undefined,
  );
  expect(await screen.findByText("Type at least 2 characters.")).toBeTruthy();
});
