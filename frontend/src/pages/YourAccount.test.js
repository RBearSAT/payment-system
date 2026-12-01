import { jsx as _jsx } from "react/jsx-runtime";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
import { navigate } from "../api/client";
const header = {
    name: "Identity",
    slug: "identity",
    base: "/identity",
    description: "",
    nav: [],
    user: "bob",
    is_admin: false,
};
const account = {
    user: "bob",
    role: "user",
    expires: "2026-11-29 10:20",
    min_len: 12,
    sessions: [
        { id: "5", current: true, started: "2026-11-29 09:00", last_seen: "2026-11-29 10:00", from: "10.0.0.1", browser: "Firefox" },
        { id: "4", current: false, started: "2026-11-28 08:00", last_seen: "2026-11-28 09:00", from: "10.0.0.2", browser: "Chrome" },
    ],
};
function show(answer = () => undefined) {
    const calls = [];
    vi.stubGlobal("fetch", vi.fn(async (p, init) => {
        const c = { path: p, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : undefined };
        calls.push(c);
        if (p.endsWith("/api/app"))
            return Response.json(header);
        return answer(c) ?? Response.json(account);
    }));
    const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(_jsx(QueryClientProvider, { client: queries, children: _jsx(MemoryRouter, { initialEntries: ["/identity/account"], children: _jsx(App, {}) }) }));
    return calls;
}
afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
});
test("who and where: this browser can't be ended here; another can; no Connectivity link", async () => {
    const calls = show((c) => (c.method === "POST" ? Response.json({ message: "That session has ended.", id: "" }) : undefined));
    expect(await screen.findByText("this browser")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Connectivity" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "End" }));
    expect(await screen.findByText("That session has ended.")).toBeTruthy();
    expect(calls.find((c) => c.method === "POST").path).toBe("/identity/api/account/sessions/4/end");
});
test("a refused password change says why, and the passwords are gone from the page", async () => {
    const calls = show((c) => c.method === "POST"
        ? Response.json({ error: "bad_request", title: "Can't do that", message: "The current password isn't right." }, { status: 400 })
        : undefined);
    await screen.findByText("this browser");
    fireEvent.change(screen.getByLabelText("Current password"), { target: { value: "old-one-here" } });
    fireEvent.change(screen.getByLabelText(/^New password at least/), { target: { value: "a-new-long-one" } });
    fireEvent.change(screen.getByLabelText("New password again"), { target: { value: "a-new-long-one" } });
    fireEvent.click(screen.getByRole("button", { name: "Change password" }));
    expect((await screen.findByText("The current password isn't right.")).className).toBe("notice error");
    expect(calls.find((c) => c.method === "POST").body).toEqual({
        current_password: "old-one-here",
        new_password: "a-new-long-one",
        confirm_password: "a-new-long-one",
    });
    expect(screen.getByLabelText("Current password").value).toBe("");
});
test("sign out everywhere: off to the sign-in page", async () => {
    const away = vi.spyOn(navigate, "signedOut").mockImplementation(() => { });
    show((c) => (c.method === "POST" ? Response.json({ message: "Signed out everywhere.", id: "" }) : undefined));
    fireEvent.click(await screen.findByRole("button", { name: "Sign out everywhere" }));
    await vi.waitFor(() => expect(away).toHaveBeenCalled());
});
