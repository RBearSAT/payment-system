import { jsx as _jsx } from "react/jsx-runtime";
import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../App";
const home = {
    user: "alice",
    is_admin: true,
    cards: [
        {
            name: "Money",
            slug: "money",
            href: "/money",
            description: "Every part of moving money in one place.",
            up: true,
            health: "Up · 2 ms",
            lines: [{ label: "Completed", value: "12" }],
            links: [
                { label: "Activity", href: "/money/activity" },
                { label: "Settlement", href: "/money/settlement" },
            ],
        },
        {
            name: "Identity",
            slug: "identity",
            href: "/identity",
            description: "Who can sign in.",
            up: false,
            health: "Not responding",
            lines: [],
            links: [],
        },
    ],
};
function show(answer) {
    const fetchMock = vi.fn(async () => answer());
    vi.stubGlobal("fetch", fetchMock);
    const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(_jsx(QueryClientProvider, { client: queries, children: _jsx(MemoryRouter, { initialEntries: ["/"], children: _jsx(App, {}) }) }));
    return fetchMock;
}
afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
});
test("a card per function: health, numbers and links; Users for an admin", async () => {
    const fetchMock = show(() => Response.json(home));
    expect(await screen.findByText("Up · 2 ms")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledWith("/api/home", expect.anything());
    const cards = [...document.querySelectorAll(".hub-card")];
    expect(cards.map((c) => c.className)).toEqual(["hub-card theme-money", "hub-card theme-identity"]);
    expect(cards[0].querySelector(".hub-health").className).toBe("hub-health ok");
    expect(cards[1].querySelector(".hub-health").className).toBe("hub-health down");
    expect(cards[0].querySelector("dl").textContent).toBe("Completed12");
    expect(cards[1].querySelector("dl")).toBeNull();
    expect(cards[0].querySelector("p.small").textContent).toBe("Activity · Settlement");
    expect(screen.getByRole("link", { name: "Users" })).toBeTruthy();
    expect(screen.getByText("alice")).toBeTruthy();
    expect(document.title).toBe("Bank");
});
test("a user: no Users link", async () => {
    show(() => Response.json({ ...home, is_admin: false, user: "bob" }));
    expect(await screen.findByText("bob")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Users" })).toBeNull();
});
test("Identity not answering: the error, still with the header", async () => {
    show(() => Response.json({ error: "identity_unavailable", title: "Sign-in unavailable", message: "Identity isn't responding." }, { status: 503 }));
    expect(await screen.findByText("Identity isn't responding.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
});
