// The Bank's React frontend. `npm run build` writes dist/: index.html (the page shell the
// Bank serves for each page in the function list's [web] pages) and assets/ (hashed, so
// nginx can let browsers keep them for good).
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  base: "/",
  build: {
    assetsDir: "assets",
    // Everything as files: the CSP (default-src 'self') allows no inline scripts or
    // data: URLs.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
  },
  server: {
    // `npm run dev`: everything that isn't the frontend's own goes to the Bank in
    // Compose (http://localhost:8000), which checks the session as usual.
    proxy: {
      "^/(.+/)?api/": "http://localhost:8000",
      "/static/": "http://localhost:8000",
    },
  },
  test: {
    environment: "jsdom",
    setupFiles: ["./src/test-setup.ts"],
    // findBy* waits up to 5 s (src/test-setup.ts): a test may take longer than that.
    testTimeout: 20000,
  },
});
