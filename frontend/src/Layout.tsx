// An app's page: the Bank's header with the app's badge and links, then the page. The
// header comes from the app's own API ({base}/api/app), so its links and theme stay
// the app's to say. The styles are src/style.css (imported in main.tsx).
import { useEffect, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, ApiFailure } from "./api/client";
import type { AppHeader } from "./api/generated/AppHeader";
import { Brand } from "./Logo";
import { NoticesLink } from "./NoticesLink";

export function Layout({
  base,
  title,
  connectivity = true,
  children,
}: {
  /** The app's base path, e.g. "/money". */
  base: string;
  /** The page's own title (or a function of the app's header); the tab shows
   * "{title} · Bank". */
  title?: string | ((app: AppHeader) => string);
  /** Whether the app has a Connectivity page (Identity hasn't). */
  connectivity?: boolean;
  /** The page, or a function of the app's header that draws it. */
  children: ReactNode | ((app: AppHeader) => ReactNode);
}) {
  const header = useQuery({
    queryKey: ["app", base],
    queryFn: () => api.get<AppHeader>(`${base}/api/app`),
    staleTime: Infinity,
  });
  const app = header.data;

  const named = typeof title === "function" ? (app ? title(app) : undefined) : title;
  useEffect(() => {
    document.title = `${named ?? app?.name ?? "Bank"} · Bank`;
  }, [named, app?.name]);
  useEffect(() => {
    if (!app) return;
    const theme = `theme-${app.slug}`;
    document.body.classList.add(theme);
    return () => document.body.classList.remove(theme);
  }, [app]);

  return (
    <>
      <header>
        <Brand />
        {app && <span className="app-badge">{app.name}</span>}
        <nav>
          {app?.nav.map((link) => (
            <a key={link.href} href={link.href}>
              {link.label}
            </a>
          ))}
          {connectivity && <a href={`${base}/connectivity`}>Connectivity</a>}
          <NoticesLink />
          <a href="/identity/account">Your account</a>
          <form method="post" action="/identity/sign-out" className="inline-form">
            <button className="small secondary">Sign out</button>
          </form>
        </nav>
      </header>
      <main>
        {header.error ? (
          <ErrorCard error={header.error} back={{ href: "/", label: "the Bank" }} />
        ) : (
          app && (typeof children === "function" ? children(app) : children)
        )}
      </main>
    </>
  );
}

/** An error, as the error pages show one. */
export function ErrorCard({
  error,
  back,
}: {
  error: unknown;
  back: { href: string; label: string };
}) {
  const failure =
    error instanceof ApiFailure
      ? error
      : new ApiFailure(0, {
          error: "unavailable",
          title: "Service unavailable",
          message: "The Bank isn't responding just now. Try again shortly.",
        });
  return (
    <section className="card">
      <h1>
        {failure.title}
        {failure.status > 0 && <span className="muted"> ({failure.status})</span>}
      </h1>
      <p>{failure.message}</p>
      <p>
        <a href={back.href}>← Back to {back.label}</a>
      </p>
      {failure.requestId && (
        <p className="muted">
          Reference: <code>{failure.requestId}</code>
        </p>
      )}
    </section>
  );
}
