import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { SettlementBatch } from "../api/generated/SettlementBatch";
import type { SettlementOverview } from "../api/generated/SettlementOverview";

const header: AppHeader = {
  name: "Settlement",
  slug: "settlement",
  base: "/money/settlement",
  description: "Write the files the banks are sent.",
  nav: [],
  user: "ann",
  is_admin: true,
};

const batchRow = {
  id: "7",
  rail: "ACH",
  status: "written",
  count: 1,
  totals: "10.00 USD",
  file_name: "ach-7.txt",
  sha: "ab".repeat(32),
  sha_short: "abababababab",
  error: "",
  created: "2026-11-29 10:00",
};

const overview: SettlementOverview = {
  key_mismatch: null,
  rotation: null,
  rails: [
    { rail: "ach", label: "ACH", format: "NACHA", pending: 2 },
    { rail: "bacs", label: "Bacs", format: "Bacs Standard 18", pending: 0 },
  ],
  awaiting: [
    {
      id: "41",
      kind: "payment",
      reference: "rent",
      amount: "10.00",
      currency: "USD",
      rail: "ACH",
      batch_id: "7",
      file_written: true,
      from_correspondent: false,
    },
    {
      id: "42",
      kind: "payment",
      reference: "abroad",
      amount: "5.00",
      currency: "GBP",
      rail: "Bacs",
      batch_id: "8",
      file_written: true,
      from_correspondent: true,
    },
  ],
  batches: [batchRow],
  outbox: "/outbox",
  nostro: null,
  nostro_error: "the correspondent didn't answer",
};

const batch: SettlementBatch = {
  batch: batchRow,
  correspondent_file_id: "",
  can_record: true,
  abroad: false,
  finish: null,
  entries: [
    {
      id: "41",
      kind: "payment",
      reference: "rent",
      from: "ACC-00000001 XXXX1234",
      to: "EXT-00000002 XXXX9876",
      amount: "10.00",
      currency: "USD",
      fx_note: "",
      status: "submitted",
      failure_reason: "",
      awaiting: true,
    },
  ],
};

type Call = { path: string; method: string; body: Record<string, string> | undefined };

function show(at: string, answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      const answered = answer(c);
      if (answered) return answered;
      return Response.json(p.includes("/batches/") ? batch : overview);
    }),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={[at]}>
        <App />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  return calls;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

test("the rails: an empty one can't be written; writing says how it went, even when it didn't", async () => {
  const calls = show("/money/settlement", (c) =>
    c.method === "POST"
      ? Response.json({ message: "Batch #9 couldn't be written: no.", is_error: true, batch_id: "9" })
      : undefined,
  );
  expect((await screen.findByRole("button", { name: "Write Bacs file" })).hasAttribute("disabled")).toBe(true);
  expect(screen.getByText("Couldn't check the nostro accounts: the correspondent didn't answer")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Write ACH file" }));
  expect((await screen.findByText("Batch #9 couldn't be written: no.")).className).toBe("notice error");
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/money/settlement/api/files");
  expect(post.body).toEqual({ rail: "ach" });
});

test("awaiting: Complete for one at home, the correspondent's word for one abroad", async () => {
  const calls = show("/money/settlement", (c) =>
    c.method === "POST" ? Response.json({ message: "Instruction #41 recorded as completed.", id: "41" }) : undefined,
  );
  expect(await screen.findByText("Reported by the correspondent")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Complete" }));
  expect(await screen.findByText("Instruction #41 recorded as completed.")).toBeTruthy();
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/money/settlement/api/results/41");
  expect(post.body).toEqual({ status: "completed" });
});

test("a batch: its file, its entries, and a refused result in the Broker's words", async () => {
  show("/money/settlement/batches/7", (c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "It's already completed." },
          { status: 400 },
        )
      : undefined,
  );
  expect(await screen.findByText("ACC-00000001 XXXX1234")).toBeTruthy();
  expect(screen.getAllByText("ach-7.txt").length).toBeGreaterThan(0);
  fireEvent.click(screen.getByRole("button", { name: "Fail" }));
  expect((await screen.findByText("It's already completed.")).className).toBe("notice error");
});

test("another outbox's batch: finished by hand once there's a reason and the check is ticked", async () => {
  const stuck: SettlementBatch = {
    ...batch,
    can_record: false,
    finish: {
      claimed_by: "O-00000000000000ff",
      can_release: true,
      can_write: true,
      needs_confirm: true,
      found_file: "",
      note: "Claimed by outbox O-00000000000000ff, which isn't this app's.",
    },
  };
  const calls = show("/money/settlement/batches/7", (c) =>
    c.method === "POST"
      ? Response.json({ message: "Batch #7 released by hand: its instructions are pending again.", id: "7" })
      : c.path.includes("/batches/")
        ? Response.json(stuck)
        : undefined,
  );
  expect(await screen.findByText(/which isn't this app's/)).toBeTruthy();
  const release = screen.getByRole("button", { name: "Release" });
  expect(release.hasAttribute("disabled")).toBe(true);
  fireEvent.change(screen.getByLabelText("Why"), { target: { value: "its pod is gone" } });
  expect(release.hasAttribute("disabled")).toBe(true);
  fireEvent.click(screen.getByLabelText(/I checked whether its file was sent/));
  expect(release.hasAttribute("disabled")).toBe(false);
  fireEvent.click(release);
  expect(await screen.findByText("Batch #7 released by hand: its instructions are pending again.")).toBeTruthy();
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/money/settlement/api/batches/7/finish");
  expect(post.body).toEqual({ action: "release", reason: "its pod is gone", confirmed: true });
});

test("no such batch: the API's 404", async () => {
  show("/money/settlement/batches/999", (c) =>
    c.path.includes("/batches/")
      ? Response.json({ error: "not_found", title: "Not found", message: "There's no such page." }, { status: 404 })
      : undefined,
  );
  expect(await screen.findByText("There's no such page.")).toBeTruthy();
});
