// Checks the frontend's wiring end to end: the Bank served the shell (so the session
// was good), nginx served this script, and the Bank's /api/shell answers as the person
// signed in.
import { useQuery } from "@tanstack/react-query";
import { api } from "../api/client";
import type { Shell } from "../api/generated/Shell";
import { ErrorCard } from "../Layout";

export function WebCheck() {
  const shell = useQuery({
    queryKey: ["shell"],
    queryFn: () => api.get<Shell>("/api/shell"),
  });
  return (
    <>
      <header>
        <a className="brand" href="/" title="Bank: every function">
          Bank
        </a>
        <span className="app-badge">Frontend check</span>
      </header>
      <main>
        {shell.error ? (
          <ErrorCard error={shell.error} back={{ href: "/", label: "the Bank" }} />
        ) : (
          <section className="card">
            <h1>Frontend check</h1>
            <p>The React frontend is working.</p>
            {shell.data && (
              <>
                <p>
                  Signed in as <strong>{shell.data.user}</strong>
                  {shell.data.is_admin && " (an admin)"}, with {shell.data.functions.length}{" "}
                  functions:
                </p>
                <ul>
                  {shell.data.functions.map((f) => (
                    <li key={f.href}>
                      <a href={f.href}>{f.name}</a>
                    </li>
                  ))}
                </ul>
              </>
            )}
            <p>
              <a href="/">← Back to the Bank</a>
            </p>
          </section>
        )}
      </main>
    </>
  );
}
