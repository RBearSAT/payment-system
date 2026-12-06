// Every page the frontend draws, by path. The Bank only sends the browser here for the
// paths in its function list's [web] pages; any other path reaching this router is one
// the Bank doesn't know the frontend draws, so a full page load lets the Bank route it.
import { Route, Routes, useLocation } from "react-router";
import { useEffect, type JSX } from "react";
import { Accounts } from "./pages/Accounts";
import { Activity } from "./pages/Activity";
import { Connectivity } from "./pages/Connectivity";
import { Days } from "./pages/Days";
import { Billers } from "./pages/Billers";
import { Bills } from "./pages/Bills";
import { Funding } from "./pages/Funding";
import { Home } from "./pages/Home";
import { Instructions } from "./pages/Instructions";
import { Ledger } from "./pages/Ledger";
import { Notices } from "./pages/Notices";
import { Overview } from "./pages/Overview";
import { Products } from "./pages/Products";
import { Batch, Settlement } from "./pages/Settlement";
import { MonthlyStatement } from "./pages/MonthlyStatement";
import { Statement } from "./pages/Statement";
import { Users } from "./pages/Users";
import { WebCheck } from "./pages/WebCheck";
import { YourAccount } from "./pages/YourAccount";

/** Every page, by its path on the Bank. Each one the Bank's function lists name in
 * [web] pages must be here (the Bank's tests check, in functions.rs): otherwise the Bank would send the
 * browser here, and ToTheBank back, for good. */
export const PAGES: Record<string, () => JSX.Element> = {
  "/": Home,
  "/web-check": WebCheck,
  "/money": Overview,
  "/money/activity": Activity,
  "/money/ledger": Ledger,
  "/accounts": Accounts,
  "/accounts/accounts/:id": Statement,
  "/accounts/accounts/:id/statements/:month": MonthlyStatement,
  "/accounts/products": Products,
  "/accounts/days": Days,
  "/accounts/notices": Notices,
  "/accounts/external": Funding,
  // One page for each app built on instruction_pages: it reads which from its path.
  "/money/transfers": Instructions,
  "/money/disbursements": Instructions,
  "/money/bill-payments": Instructions,
  "/money/bill-payments/bills": Bills,
  "/money/bill-payments/billers": Billers,
  "/money/settlement": Settlement,
  "/money/settlement/batches/:id": Batch,
  "/identity/account": YourAccount,
  "/identity/users": Users,
  // Every component's: one page, which reads the component from its path.
  "/accounts/connectivity": Connectivity,
  "/money/connectivity": Connectivity,
  "/money/transfers/connectivity": Connectivity,
  "/money/disbursements/connectivity": Connectivity,
  "/money/bill-payments/connectivity": Connectivity,
  "/accounts/external/connectivity": Connectivity,
  "/money/settlement/connectivity": Connectivity,
};

export function App() {
  return (
    <Routes>
      {Object.entries(PAGES).map(([path, Page]) => (
        <Route key={path} path={path} element={<Page />} />
      ))}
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
