/** An API call that failed, with what the server said. */
export class ApiFailure extends Error {
    status;
    code;
    title;
    /** The Bank's ID for the request, to find it in the logs; null if none came back. */
    requestId;
    constructor(status, body, requestId = null) {
        super(body.message);
        this.name = "ApiFailure";
        this.status = status;
        this.code = body.error;
        this.title = body.title;
        this.requestId = requestId;
    }
}
/** Where to sign in, and back to the page the browser is on. */
export function signInUrl(location) {
    return `/identity/sign-in?return=${encodeURIComponent(location.pathname + location.search)}`;
}
/** Off to sign in. An object, so tests can replace it. */
export const navigate = {
    toSignIn: () => window.location.assign(signInUrl(window.location)),
    /** Signed out on purpose: the sign-in page says so. */
    signedOut: () => window.location.assign("/identity/sign-in?signed_out=1"),
};
async function call(method, path, body) {
    const headers = { Accept: "application/json" };
    if (body !== undefined)
        headers["Content-Type"] = "application/json";
    const response = await fetch(path, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        credentials: "same-origin",
        // Someone's data: never from the browser's cache.
        cache: "no-store",
    });
    if (response.status === 401) {
        navigate.toSignIn();
        // The page is going away: no error to show meanwhile.
        return new Promise(() => { });
    }
    if (!response.ok) {
        throw new ApiFailure(response.status, await errorBody(response), response.headers.get("X-Request-Id"));
    }
    return (await response.json());
}
/** What went wrong, even when the answer isn't one of ours (a proxy's 502 page, say). */
async function errorBody(response) {
    try {
        const body = (await response.json());
        if (typeof body.error === "string" && typeof body.message === "string") {
            return {
                error: body.error,
                title: body.title ?? "Something went wrong",
                message: body.message,
            };
        }
    }
    catch {
        // Not JSON: fall through.
    }
    return {
        error: "unavailable",
        title: "Service unavailable",
        message: "The Bank isn't responding just now. Try again shortly.",
    };
}
export const api = {
    get: (path) => call("GET", path),
    post: (path, body) => call("POST", path, body),
    put: (path, body) => call("PUT", path, body),
    delete: (path) => call("DELETE", path),
};
