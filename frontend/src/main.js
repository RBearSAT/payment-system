import { jsx as _jsx } from "react/jsx-runtime";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "./App";
// The Bank's one stylesheet: bundled here (hashed, under /assets/); the Bank also serves
// it at /static/style.css for the pages drawn on the server (sign-in, errors).
import "./style.css";
const queries = new QueryClient();
createRoot(document.getElementById("root")).render(_jsx(StrictMode, { children: _jsx(QueryClientProvider, { client: queries, children: _jsx(BrowserRouter, { children: _jsx(App, {}) }) }) }));
