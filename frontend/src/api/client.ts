// Talking to the Bank's JSON APIs: the Bank's own (/api/shell) and each component's
// ({base}/api/…). Same origin, so the browser sends the session cookie itself; nothing
// here ever sees or stores it.
//
// - Without a session (401) the browser goes to sign in, and comes back to this page.
// - Any other error becomes an ApiFailure, with the words the pages would show and the
//   request's ID (X-Request-Id, from the Bank) as a reference to quote.
// - Writes are JSON, which no HTML form on another site can send (see webapi.rs).
import type { ApiErrorBody } from "./generated/ApiErrorBody";

/** An API call that failed, with what the server said. */
export class ApiFailure extends Error {
  readonly status: number;
  readonly code: string;
  readonly title: string;
  /** The Bank's ID for the request, to find it in the logs; null if none came back. */
  readonly requestId: string | null;

  constructor(status: number, body: ApiErrorBody, requestId: string | null = null) {
    super(body.message);
    this.name = "ApiFailure";
    this.status = status;
    this.code = body.error;
    this.title = body.title;
    this.requestId = requestId;
  }
}

/** Where to sign in, and back to the page the browser is on. */
export function signInUrl(location: Pick<Location, "pathname" | "search">): string {
  return `/identity/sign-in?return=${encodeURIComponent(location.pathname + location.search)}`;
}

/** Off to sign in. An object, so tests can replace it. */
export const navigate = {
  toSignIn: () => window.location.assign(signInUrl(window.location)),
  /** Signed out on purpose: the sign-in page says so. */
  signedOut: () => window.location.assign("/identity/sign-in?signed_out=1"),
};

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Accept: "application/json" };
  if (body !== undefined) headers["Content-Type"] = "application/json";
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
    return new Promise<T>(() => {});
  }
  if (!response.ok) {
    throw new ApiFailure(
      response.status,
      await errorBody(response),
      response.headers.get("X-Request-Id"),
    );
  }
  return (await response.json()) as T;
}

/** What went wrong, even when the answer isn't one of ours (a proxy's 502 page, say). */
async function errorBody(response: Response): Promise<ApiErrorBody> {
  try {
    const body = (await response.json()) as Partial<ApiErrorBody>;
    if (typeof body.error === "string" && typeof body.message === "string") {
      return {
        error: body.error,
        title: body.title ?? "Something went wrong",
        message: body.message,
      };
    }
  } catch {
    // Not JSON: fall through.
  }
  return {
    error: "unavailable",
    title: "Service unavailable",
    message: "The Bank isn't responding just now. Try again shortly.",
  };
}

export const api = {
  get: <T>(path: string) => call<T>("GET", path),
  post: <T>(path: string, body: unknown) => call<T>("POST", path, body),
  put: <T>(path: string, body: unknown) => call<T>("PUT", path, body),
  delete: <T>(path: string) => call<T>("DELETE", path),
};
