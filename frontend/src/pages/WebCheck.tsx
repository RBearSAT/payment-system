/** Phase 0's check that the frontend is wired up: the Bank served the shell (so the
 * session was good), and nginx served this script. */
export function WebCheck() {
  return (
    <main>
      <h1>Frontend check</h1>
      <p>The React frontend is working.</p>
      <p>
        <a href="/">Back to the Bank</a>
      </p>
    </main>
  );
}
