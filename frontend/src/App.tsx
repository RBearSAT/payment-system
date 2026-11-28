// Every page the frontend draws, by path. The Bank only sends the browser here for the
// paths in its function list's [web] pages; any other path reaching this router is one
// the Bank doesn't know the frontend draws, so a full page load lets the Bank route it.
import { Route, Routes, useLocation } from "react-router";
import { useEffect } from "react";
import { WebCheck } from "./pages/WebCheck";

export function App() {
  return (
    <Routes>
      <Route path="/web-check" element={<WebCheck />} />
      <Route path="*" element={<ToTheBank />} />
    </Routes>
  );
}

/** A page this frontend doesn't draw: load it from the Bank instead. */
function ToTheBank() {
  const { pathname, search } = useLocation();
  useEffect(() => {
    window.location.replace(pathname + search);
  }, [pathname, search]);
  return null;
}
