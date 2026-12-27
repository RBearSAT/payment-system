import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import { baseOf } from "./Connectivity";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Connectivity } from "../api/generated/Connectivity";

const header: AppHeader = {
  name: "Funds Transfer",
  slug: "transfers",
  base: "/money/transfers",
  description: "",
  nav: [],
  user: "alice",
  is_admin: true,
};

const up: Connectivity = {
  app: { name: "Funds Transfer", hostname: "instruction-app-abc", version: "0.1.0" },
  broker: {
    url: "https://broker:8080",
    reachable: true,
    hostname: "broker-xyz",
    version: "0.1.0",
    latency_ms: 3.14159,
    error: null,
  },
  database: {
    state: "ok",
    target: "db:5432/payments",
    server_version: "17.2",
    latency_ms: 0.55,
    error: null,
  },
  checked_at: "2026-11-29 14:03:12 UTC",
};

function answer(check: Connectivity, app: AppHeader = header) {
  const fetchMock = vi.fn(async (path: string) =>
    path === "/money/transfers/api/app" ? Response.json(app) : Response.json(check),
  );
  vi.stubGlobal("fetch", fetchMock);
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={["/money/transfers/connectivity"]}>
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

test("the component is the path the page is under", () => {
  expect(baseOf("/money/transfers/connectivity")).toBe("/money/transfers");
  expect(baseOf("/accounts/connectivity")).toBe("/accounts");
  expect(baseOf("/money/connectivity")).toBe("/money");
});

test("every hop up: the app, the Broker and the database, with their details", async () => {
  const fetchMock = answer(up);
  expect(await screen.findByText("instruction-app-abc")).toBeTruthy();
  expect(fetchMock).toHaveBeenCalledWith("/money/transfers/api/connectivity", expect.anything());
  const hops = [...document.querySelectorAll("li.hop")];
  expect(hops.map((h) => h.className)).toEqual(["hop ok", "hop ok", "hop ok"]);
  expect(hops.map((h) => h.querySelector(".state")!.textContent)).toEqual(["Up", "Up", "Connected"]);
  expect(screen.getByText("Funds Transfer app")).toBeTruthy();
  expect(screen.getByText("broker-xyz")).toBeTruthy();
  expect(screen.getByText("3.1 ms")).toBeTruthy();
  expect(screen.getByText("PostgreSQL 17.2")).toBeTruthy();
  expect(screen.getByText("0.6 ms")).toBeTruthy();
  expect(screen.getByRole("link", { name: "/money/transfers/status" })).toBeTruthy();
  expect(document.title).toBe("Connectivity · Funds Transfer · Bank");
});

test("the Broker unreachable: it says why, and the database can't be checked", async () => {
  answer({
    ...up,
    broker: { ...up.broker, reachable: false, hostname: null, version: null, latency_ms: null, error: "connection refused" },
    database: { state: "unknown", target: null, server_version: null, latency_ms: null, error: null },
  });
  expect(await screen.findByText("connection refused")).toBeTruthy();
  const hops = [...document.querySelectorAll("li.hop")];
  expect(hops.map((h) => h.className)).toEqual(["hop ok", "hop down", "hop unknown"]);
  expect(hops[1].querySelector(".state")!.textContent).toBe("Unreachable");
  expect(screen.getByText("Can't check: the Broker didn't answer.")).toBeTruthy();
});

test("a user (not an admin) sees which hops are up, and nothing about them", async () => {
  answer(
    {
      app: { name: "Funds Transfer", hostname: null, version: null },
      broker: { url: null, reachable: true, hostname: null, version: null, latency_ms: null, error: null },
      database: { state: "ok", target: null, server_version: null, latency_ms: null, error: null },
      checked_at: up.checked_at,
    },
    { ...header, is_admin: false },
  );
  expect(await screen.findByText("Connected")).toBeTruthy();
  const hops = [...document.querySelectorAll("li.hop")];
  expect(hops.map((h) => h.className)).toEqual(["hop ok", "hop ok", "hop ok"]);
  expect(document.querySelectorAll("li.hop dl")).toHaveLength(0);
  expect(screen.queryByText("Can't check: the Broker didn't answer.")).toBeNull();
  expect(screen.queryByRole("link", { name: "/money/transfers/status" })).toBeNull();
});

test("Check again checks again, without leaving the page", async () => {
  const fetchMock = answer(up);
  await screen.findByText("instruction-app-abc");
  const checks = () => fetchMock.mock.calls.filter(([p]) => p.endsWith("/api/connectivity")).length;
  expect(checks()).toBe(1);
  fireEvent.click(screen.getByRole("link", { name: /Check again|Checking/ }));
  await vi.waitFor(() => expect(checks()).toBe(2));
});
