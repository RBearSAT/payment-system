import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { Overview } from "./Overview";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Overview as OverviewData } from "../api/generated/Overview";

const header: AppHeader = {
  name: "Money",
  slug: "money",
  base: "/money",
  description: "Every part of moving money in one place.",
  nav: [{ label: "Overview", href: "/money" }],
  user: "alice",
  is_admin: true,
};

const transfers = {
  name: "Funds Transfer",
  slug: "transfers",
  description: "Move money.",
  url: "/money/transfers",
  up: true,
  health: "Up · 3 ms",
  stats: [
    { label: "Pending", value: "2" },
    { label: "Completed", value: "5" },
  ],
  volumes: ["1,234.50 USD", "10.00 EUR"],
};

function answer(overview: OverviewData) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (path: string) =>
      path === "/money/api/app" ? Response.json(header) : Response.json(overview),
    ),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter>
        <Overview />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test("a card per component, with its health, numbers and volumes; the system below", async () => {
  answer({
    cards: [
      transfers,
      { ...transfers, name: "Settlement", slug: "settlement", url: "/money/settlement", up: false, health: "Not responding", stats: [], volumes: [] },
    ],
    broker: { hostname: "broker-abc", version: "0.1.0", database_connected: true, database_target: "db:5432/payments" },
    broker_error: null,
  });
  const card = await screen.findByRole("link", { name: /Funds Transfer/ });
  expect(screen.getByText("Every part of moving money in one place.")).toBeTruthy();
  expect(card.getAttribute("href")).toBe("/money/transfers");
  expect(card.className).toBe("hub-card theme-transfers");
  expect(card.textContent).toContain("Up · 3 ms");
  expect(card.textContent).toContain("Pending2");
  expect(card.textContent).toContain("1,234.50 USD · 10.00 EUR");
  const down = screen.getByRole("link", { name: /Settlement/ });
  expect(down.querySelector(".hub-health")!.className).toBe("hub-health down");
  expect(down.querySelector(".hub-stats")).toBeNull();
  expect(screen.getByText("broker-abc")).toBeTruthy();
  expect(screen.getByText("db:5432/payments")).toBeTruthy();
  expect(screen.queryByRole("status")).toBeNull();
  expect(document.title).toBe("Money · Bank");
});

test("without the Broker: cards without numbers, and it says so", async () => {
  answer({
    cards: [{ ...transfers, stats: [], volumes: [] }],
    broker: null,
    broker_error: "The Payment Broker isn't responding, so numbers aren't shown.",
  });
  expect((await screen.findByRole("status")).textContent).toContain("isn't responding");
  expect(screen.getByText("not responding")).toBeTruthy();
  expect(screen.getByText("unknown")).toBeTruthy();
  expect(screen.getByRole("link", { name: /Funds Transfer/ }).querySelector(".hub-stats")).toBeNull();
});
