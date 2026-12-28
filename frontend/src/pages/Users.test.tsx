import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import type { AppHeader } from "../api/generated/AppHeader";
import type { Users } from "../api/generated/Users";

const header: AppHeader = {
  name: "Identity",
  slug: "identity",
  base: "/identity",
  description: "",
  nav: [{ label: "Users", href: "/identity/users" }],
  user: "ann",
  is_admin: true,
};

const users: Users = {
  me: "ann",
  min_len: 12,
  users: [
    { id: "1", name: "ann", role: "admin", active: true, is_me: true, created: "2026-11-01 09:00", password_changed: "2026-11-01 09:00", authenticator: "set up 2026-11-01 09:05" },
    { id: "2", name: "bob", role: "user", active: true, is_me: false, created: "2026-11-02 09:00", password_changed: "2026-11-02 09:00", authenticator: "setup code until 2026-11-09 09:00" },
  ],
};

type Call = { path: string; method: string; body: Record<string, string> | undefined };

function show(answer: (c: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (p: string, init?: RequestInit) => {
      const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
      calls.push(c);
      if (p.endsWith("/api/app")) return Response.json(header);
      return answer(c) ?? Response.json(users);
    }),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <MemoryRouter initialEntries={["/identity/users"]}>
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

test("everyone listed; the admin can't change themselves, but can change bob", async () => {
  const calls = show((c) => (c.method === "POST" ? Response.json({ message: "bob changed.", id: "" }) : undefined));
  expect(await screen.findByText("(you)")).toBeTruthy();
  // Only bob's row has Make admin / Disable.
  expect(screen.getAllByRole("button", { name: "Disable" })).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Make admin" }));
  expect(await screen.findByText("bob changed.")).toBeTruthy();
  const post = calls.find((c) => c.method === "POST")!;
  expect(post.path).toBe("/identity/api/users/2");
  expect(post.body).toEqual({ to: "admin" });
});

test("a refused new user says why, keeps the name and drops the passwords", async () => {
  const calls = show((c) =>
    c.method === "POST"
      ? Response.json(
          { error: "bad_request", title: "Can't do that", message: "There's already a user called bob." },
          { status: 400 },
        )
      : undefined,
  );
  await screen.findByText("(you)");
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "bob" } });
  fireEvent.change(screen.getByLabelText(/^Password at least/), { target: { value: "a-long-password" } });
  fireEvent.change(screen.getByLabelText("Password again"), { target: { value: "a-long-password" } });
  fireEvent.click(screen.getByRole("button", { name: "Add user" }));
  expect(await screen.findByText("There's already a user called bob.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")!.body).toEqual({
    name: "bob",
    role: "user",
    password: "a-long-password",
    confirm_password: "a-long-password",
  });
  expect((screen.getByLabelText(/^Name/) as HTMLInputElement).value).toBe("bob");
  expect((screen.getByLabelText(/^Password at least/) as HTMLInputElement).value).toBe("");
});

test("setting someone's password posts it to their /password", async () => {
  const calls = show((c) =>
    c.method === "POST" ? Response.json({ message: "bob's password set; their sessions have ended.", id: "" }) : undefined,
  );
  await screen.findByText("(you)");
  fireEvent.change(screen.getByLabelText("New password for bob"), { target: { value: "another-long-one" } });
  fireEvent.change(screen.getByLabelText("New password again for bob"), { target: { value: "another-long-one" } });
  fireEvent.click(screen.getAllByRole("button", { name: "Set" })[1]);
  expect(await screen.findByText("bob's password set; their sessions have ended.")).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")!.path).toBe("/identity/api/users/2/password");
});

test("not an admin: the API's 403, in its words", async () => {
  show(() =>
    Response.json({ error: "admins_only", title: "Admins only", message: "Only admins may manage users." }, { status: 403 }),
  );
  expect(await screen.findByText("Only admins may manage users.")).toBeTruthy();
});

test("a new setup code for bob (not for yourself), its words shown", async () => {
  const words = "bob's authenticator is reset and their sessions have ended. Their new setup code is ABCD-EFGH-JKLM-NPQR.";
  const calls = show((c) => (c.method === "POST" ? Response.json({ message: words, id: "" }) : undefined));
  expect(await screen.findByText("setup code until 2026-11-09 09:00")).toBeTruthy();
  expect(screen.getAllByText("New setup code…")).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Reset and issue code" }));
  expect(await screen.findByText(words)).toBeTruthy();
  expect(calls.find((c) => c.method === "POST")!.path).toBe("/identity/api/users/2/setup-code");
});
