import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter, Route, Routes } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { Activity } from "./Activity";
import type { Activity as ActivityData } from "../api/generated/Activity";
import type { AppHeader } from "../api/generated/AppHeader";

const header: AppHeader = {
  name: "Money",
  slug: "money",
  base: "/money",
  description: "Every part of moving money in one place.",
  nav: [{ label: "Activity", href: "/money/activity" }],
  user: "alice",
  is_admin: true,
};

const row = (id: number, actor: string) => ({
  id: String(id),
  at: "2026-11-29 14:03:12",
  actor,
  via: "web apps",
  action: "instruction.create",
  target: `instruction ${id}`,
  detail: "10.00 USD",
  request_id: id === 1 ? null : `R-00000000000000${String(id).padStart(2, "0")}`,
});

/** Answers like the Money app: everyone's, or one person's with ?actor=. */
function money(admin: boolean) {
  const all = [row(2, "bob"), row(1, "alice")];
  const fetchMock = vi.fn(async (path: string) => {
    if (path === "/money/api/app") return Response.json({ ...header, is_admin: admin });
    const url = new URL(path, "http://bank.localhost");
    if (url.pathname === "/money/api/activity") {
      const actor = admin ? url.searchParams.get("actor") : null;
      if (actor === "no good") {
        return Response.json(
          { error: "bad_request", title: "Can't do that", message: "That isn't a user name." },
          { status: 400, headers: { "X-Request-Id": "R-feedfacecafebeef" } },
        );
      }
      const body: ActivityData = {
        actor,
        admin,
        rows: admin ? all.filter((r) => !actor || r.actor === actor) : [row(1, "alice")],
      };
      return Response.json(body);
    }
    return Response.json({ error: "not_found", title: "Not found", message: "No." }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function draw(path: string) {
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={[path]}>
        <Routes>
          <Route path="/money/activity" element={<Activity />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const actors = () =>
  screen.getAllByRole("row").slice(1).map((tr) => tr.querySelectorAll("td")[1].textContent);

test("an admin sees everyone's changes, newest first", async () => {
  money(true);
  draw("/money/activity");
  expect(await screen.findByText("instruction 2")).toBeTruthy();
  expect(actors()).toEqual(["bob", "alice"]);
  expect(screen.getByText(/Every change, who made it/).textContent).toContain("(2 shown)");
  expect(document.title).toBe("Activity · Money · Bank");
});

test("picking a person shows only theirs, without leaving the page, and back", async () => {
  const fetchMock = money(true);
  draw("/money/activity");
  fireEvent.click(await screen.findByRole("link", { name: "bob" }));
  expect(await screen.findByText("show everyone's")).toBeTruthy();
  expect(actors()).toEqual(["bob"]);
  expect(fetchMock).toHaveBeenCalledWith("/money/api/activity?actor=bob", expect.anything());
  fireEvent.click(screen.getByRole("link", { name: "show everyone's" }));
  expect(await screen.findByText("instruction 1")).toBeTruthy();
  expect(actors()).toEqual(["bob", "alice"]);
});

test("a user sees only their own", async () => {
  money(false);
  draw("/money/activity?actor=bob");
  expect(await screen.findByText("instruction 1")).toBeTruthy();
  expect(actors()).toEqual(["alice"]);
  expect(screen.getByText(/Every change you made/)).toBeTruthy();
  expect(screen.queryByText("show everyone's")).toBeNull();
});

test("a name that isn't one: the API's words", async () => {
  money(true);
  draw("/money/activity?actor=no%20good");
  expect(await screen.findByText("That isn't a user name.")).toBeTruthy();
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Can't do that (400)");
  expect(screen.getByText("R-feedfacecafebeef").closest("p")?.textContent).toBe(
    "Reference: R-feedfacecafebeef",
  );
});

test("each change names the request that made it, when it has one", async () => {
  money(true);
  draw("/money/activity");
  expect(await screen.findByText("R-0000000000000002")).toBeTruthy();
  const cells = screen.getAllByRole("row")[2].querySelectorAll("td");
  expect(cells[cells.length - 1].textContent).toBe("");
});
