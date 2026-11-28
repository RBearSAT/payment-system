import { render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { expect, test } from "vitest";
import { App } from "./App";

test("draws the check page", () => {
  render(
    <MemoryRouter initialEntries={["/web-check"]}>
      <App />
    </MemoryRouter>,
  );
  expect(screen.getByRole("heading").textContent).toBe("Frontend check");
});
