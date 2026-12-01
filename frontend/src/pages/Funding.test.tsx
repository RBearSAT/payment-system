import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Funding } from "../api/generated/Funding";

const header: AppHeader = {
  name: "External accounts",
  slug: "external-accounts",
  base: "/accounts/external",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const row = {
  head: { owner: "bob", count: "1 account", totals: "" },
  id: "12",
  account_ref: "EXT-00000012",
  name: "Bob Jones",
  kind: "US bank · checking",
  bank_code: "021000021",
  bank_code_label: "Routing",
  number: "XXXXX6789",
  currency: "USD",
  status: "active",
  opened: "2026-11-29",
  owner: "bob",
  can_freeze: true,
  can_unfreeze: false,
  can_close: true,
};

const funding: Funding = { admin: true, filter: null, rows: [row], limit: 50, wire_currencies: ["CAD", "JPY"] };

type Call = { path: string; method: string; body: unknown };

function show(path: string, answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  const fetchMock = vi.fn(async (p: string, init?: RequestInit) => {
    const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
    calls.push(c);
    if (p === "/accounts/external/api/app") return Response.json(header);
    return answer(c) ?? Response.json(funding);
  });
  vi.stubGlobal("fetch", fetchMock);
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

const lists = (calls: Call[]) => calls.filter((c) => c.method === "GET" && c.path.includes("/api/accounts"));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test("the list: an admin's, grouped by owner, masked, with the actions allowed", async () => {
  show("/accounts/external");
  expect(await screen.findAllByText("EXT-00000012")).toBeTruthy();
  expect(screen.getByText("Everyone's accounts", { exact: false })).toBeTruthy();
  expect(document.querySelector("tr.owner-group")!.textContent).toBe("bob · 1 account");
  expect(screen.getByText("XXXXX6789")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Freeze" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Unfreeze" })).toBeNull();
  expect(screen.getByText("Give to…")).toBeTruthy();
  expect(screen.getByPlaceholderText("an Identity user name")).toBeTruthy();
});

test("a status tab asks for that status", async () => {
  const calls = show("/accounts/external?status=frozen", () => Response.json({ ...funding, filter: "frozen", rows: [] }));
  expect(await screen.findByText("No frozen accounts.")).toBeTruthy();
  expect(lists(calls)[0].path).toBe("/accounts/external/api/accounts?status=frozen");
});

test("adding a UK account: its fields, its currency fixed, then the notice and the list again", async () => {
  const calls = show("/accounts/external?new=uk_bank", (c) =>
    c.method === "POST" ? Response.json({ message: "Account EXT-00000013 opened.", id: "13" }) : undefined,
  );
  await screen.findAllByText("EXT-00000012");
  expect(screen.getByText("GBP")).toBeTruthy();
  fireEvent.change(screen.getByLabelText("Holder name"), { target: { value: "Jane Doe" } });
  fireEvent.change(screen.getByLabelText(/Sort code/), { target: { value: "12-34-56" } });
  fireEvent.change(screen.getByLabelText(/Account number/), { target: { value: "31415926" } });
  fireEvent.click(screen.getByRole("button", { name: "Add account" }));
  expect(await screen.findByText("Account EXT-00000013 opened.")).toBeTruthy();
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/accounts/external/api/accounts");
  expect(post.body).toMatchObject({
    kind: "uk_bank",
    name: "Jane Doe",
    sort_code: "12-34-56",
    account_number: "31415926",
    currency: "GBP",
  });
  await vi.waitFor(() => expect(lists(calls).length).toBe(2));
});

test("a refused add: the reason, the rest kept, the number cleared", async () => {
  show("/accounts/external?new=us_bank", (c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "That routing number's check digit is wrong." },
          { status: 400 },
        )
      : undefined,
  );
  await screen.findAllByText("EXT-00000012");
  fireEvent.change(screen.getByLabelText("Holder name"), { target: { value: "Jane Doe" } });
  fireEvent.change(screen.getByLabelText(/Routing number/), { target: { value: "021000022" } });
  fireEvent.change(screen.getByLabelText(/Account number/), { target: { value: "123456789" } });
  fireEvent.click(screen.getByRole("button", { name: "Add account" }));
  expect(await screen.findByText("That routing number's check digit is wrong.")).toBeTruthy();
  expect((screen.getByLabelText("Holder name") as HTMLInputElement).value).toBe("Jane Doe");
  expect((screen.getByLabelText(/Routing number/) as HTMLInputElement).value).toBe("021000022");
  expect((screen.getByLabelText(/Account number/) as HTMLInputElement).value).toBe("");
  expect(screen.getByText(/please re-type it/)).toBeTruthy();
});

test("freezing: the account's status, then the notice; a refusal says why", async () => {
  let refuse = false;
  const calls = show("/accounts/external", (c) => {
    if (c.method !== "POST") return undefined;
    return refuse
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "Account EXT-00000012 is closed and can't be frozen." },
          { status: 400 },
        )
      : Response.json({ message: "Account EXT-00000012 is now frozen.", id: "12" });
  });
  fireEvent.click(await screen.findByRole("button", { name: "Freeze" }));
  expect(await screen.findByText("Account EXT-00000012 is now frozen.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")).toMatchObject({
    path: "/accounts/external/api/accounts/12/status",
    body: { status: "frozen" },
  });
  refuse = true;
  fireEvent.click(screen.getByRole("button", { name: "Freeze" }));
  const n = await screen.findByText("Account EXT-00000012 is closed and can't be frozen.");
  expect(n.className).toBe("notice error");
});
