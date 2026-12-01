import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { api, ApiFailure, navigate, signInUrl } from "./client";
const json = (status, body) => new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
});
let fetchMock;
beforeEach(() => {
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
});
test("a GET: same-origin, never cached, the JSON back", async () => {
    fetchMock.mockResolvedValue(json(200, { name: "Money" }));
    expect(await api.get("/money/api/app")).toEqual({ name: "Money" });
    const [path, init] = fetchMock.mock.calls[0];
    expect(path).toBe("/money/api/app");
    expect(init).toMatchObject({ method: "GET", credentials: "same-origin", cache: "no-store" });
    expect(init.headers["Content-Type"]).toBeUndefined();
});
test("a write is JSON", async () => {
    fetchMock.mockResolvedValue(json(200, { id: 1 }));
    await api.post("/money/api/x", { amount: 1 });
    const [, init] = fetchMock.mock.calls[0];
    expect(init.method).toBe("POST");
    expect(init.headers["Content-Type"]).toBe("application/json");
    expect(init.body).toBe('{"amount":1}');
});
test("signed out: off to sign in, and no error meanwhile", async () => {
    const toSignIn = vi.spyOn(navigate, "toSignIn").mockImplementation(() => { });
    fetchMock.mockResolvedValue(json(401, { error: "sign_in", title: "Signed out", message: "Sign in." }));
    let settled = false;
    void api.get("/money/api/app").finally(() => (settled = true));
    await vi.waitFor(() => expect(toSignIn).toHaveBeenCalledOnce());
    await new Promise((r) => setTimeout(r, 10));
    expect(settled).toBe(false);
});
test("an error says what the server said", async () => {
    fetchMock.mockResolvedValue(json(403, { error: "admins_only", title: "Admins only", message: "Only admins may use this." }));
    const failure = await api.get("/money/settlement/api/app").catch((e) => e);
    expect(failure).toBeInstanceOf(ApiFailure);
    expect(failure).toMatchObject({
        status: 403,
        code: "admins_only",
        title: "Admins only",
        message: "Only admins may use this.",
    });
});
test("an answer that isn't ours (a proxy's page) is still an ApiFailure", async () => {
    fetchMock.mockResolvedValue(new Response("<html>Bad gateway</html>", { status: 502 }));
    const failure = await api.get("/money/api/app").catch((e) => e);
    expect(failure).toMatchObject({ status: 502, code: "unavailable" });
});
test("sign-in comes back to the whole path", () => {
    expect(signInUrl({ pathname: "/money/activity", search: "?page=2" })).toBe("/identity/sign-in?return=%2Fmoney%2Factivity%3Fpage%3D2");
});
