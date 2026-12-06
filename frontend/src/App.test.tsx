import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./App";
import { Layout } from "./Layout";
import type { AppHeader } from "./api/generated/AppHeader";
import type { Shell } from "./api/generated/Shell";

function answer(byPath: Record<string, [number, unknown]>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (path: string) => {
      const [status, body] = byPath[path] ?? [404, { error: "not_found", title: "Not found", message: "No." }];
      return new Response(JSON.stringify(body), { status });
    }),
  );
}

function draw(ui: ReactNode, path = "/") {
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={[path]}>{ui}</MemoryRouter>
    </QueryClientProvider>,
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  document.body.className = "";
});

test("the check page says who is signed in, from /api/shell", async () => {
  const shell: Shell = {
    user: "alice",
    is_admin: true,
    functions: [{ name: "Money", slug: "money", href: "/money", description: "", links: [] }],
  };
  answer({ "/api/shell": [200, shell] });
  draw(<App />, "/web-check");
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Frontend check");
  expect((await screen.findByText("alice")).tagName).toBe("STRONG");
  expect(screen.getByRole("link", { name: "Money" }).getAttribute("href")).toBe("/money");
});

test("an app's page has the app's header and theme, from {base}/api/app", async () => {
  const header: AppHeader = {
    name: "Money",
    slug: "money",
    base: "/money",
    description: "Every part of moving money in one place.",
    nav: [
      { label: "Overview", href: "/money" },
      { label: "Activity", href: "/money/activity" },
    ],
    user: "alice",
    is_admin: true,
  };
  answer({ "/money/api/app": [200, header] });
  draw(
    <Layout base="/money" title="Activity">
      <p>the page</p>
    </Layout>,
  );
  expect(await screen.findByText("the page")).toBeTruthy();
  expect(screen.getByText("Money", { selector: ".app-badge" })).toBeTruthy();
  const links = screen.getAllByRole("link").map((a) => [a.textContent, a.getAttribute("href")]);
  expect(links).toEqual([
    ["Mock National Bank", "/"],
    ["Overview", "/money"],
    ["Activity", "/money/activity"],
    ["Connectivity", "/money/connectivity"],
    ["Notices", "/accounts/notices"],
    ["Your account", "/identity/account"],
  ]);
  expect(document.body.classList.contains("theme-money")).toBe(true);
  expect(document.title).toBe("Activity · Bank");
});

test("an app that refuses: its error, as the error pages show it, and not the page", async () => {
  answer({
    "/money/settlement/api/app": [
      403,
      { error: "admins_only", title: "Admins only", message: "Only admins may use this." },
    ],
  });
  draw(
    <Layout base="/money/settlement">
      <p>the page</p>
    </Layout>,
  );
  expect((await screen.findByRole("heading", { level: 1 })).textContent).toBe("Admins only (403)");
  expect(screen.queryByText("the page")).toBeNull();
});
