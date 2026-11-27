import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { BoardPlan } from "../lib/boardState";
import { app } from "../lib/store";
import { fixtureState } from "../test/fixtures";
import PlansView from "./PlansView.svelte";

/**
 * PlansView — the Plans page: the board's open plans, the closed group, the
 * backlog column beside them, and the splitter that sizes it. These tests
 * prove the page's own behaviour: it groups the board by status, an empty
 * board still shows the backlog an idea is planned from, a saved backlog
 * width is clamped to the page's limit, and the splitter's arrow keys resize
 * the column and remember it.
 */

/** One board plan with sensible defaults. */
function plan(over: Partial<BoardPlan> & { id: string; title: string }): BoardPlan {
  const { id, title, ...rest } = over;
  return {
    id,
    title,
    goal: "A goal the plan works toward.",
    kind: "feature",
    status: "open",
    closed_at_ms: null,
    report_path: null,
    steps: [{ number: 1, header: null, text: "Do the work", done: false, workers: [] }],
    ...rest,
  };
}

/** The backlog column the splitter sizes. */
function backlogColumn(): HTMLElement {
  const column = document.querySelector(".backlog-column");
  if (!(column instanceof HTMLElement)) throw new Error("the page has no backlog column");
  return column;
}

beforeEach(() => {
  localStorage.clear();
  app.set(fixtureState());
});

afterEach(() => {
  document.body.className = "";
});

describe("PlansView board", () => {
  it("lists open plans and keeps closed ones in the closed group", async () => {
    app.set({
      ...fixtureState(),
      board: [
        plan({ id: "plan-open", title: "Open plan" }),
        plan({ id: "plan-closed", title: "Closed plan", status: "closed", closed_at_ms: 1_787_400_000_000 }),
      ],
    });
    render(PlansView);

    const page = await screen.findByRole("region", { name: "Plans" });
    expect(within(page).getByRole("heading", { name: "Open plan" })).toBeTruthy();
    const closed = page.querySelector("details.closed") as HTMLDetailsElement;
    expect(closed.open, "the closed group starts collapsed").toBe(false);
    expect(closed.querySelector("summary")?.textContent).toContain("Closed");
    expect(within(closed).getByRole("heading", { name: "Closed plan" })).toBeTruthy();
  });

  it("an empty board still shows the backlog a plan is written from", async () => {
    app.set({ ...fixtureState(), board: [] });
    render(PlansView);

    const page = await screen.findByRole("region", { name: "Plans" });
    expect(within(page).getByRole("heading", { name: "No plans" })).toBeTruthy();
    const backlog = within(page).getByRole("region", { name: "Backlog" });
    expect(within(backlog).getByText(/Ideas that are not plans yet/)).toBeTruthy();
    expect(within(backlog).getByRole("textbox", { name: "New backlog item" })).toBeTruthy();
  });
});

describe("PlansView splitter", () => {
  it("clamps a saved backlog width to the page's limit", async () => {
    localStorage.setItem("mnemo2.plans.backlogWidth", "9000");
    app.set({ ...fixtureState(), board: [] });
    render(PlansView);

    await screen.findByRole("region", { name: "Plans" });
    // jsdom's window is 1024 wide, so the 60% limit is 614px.
    await waitFor(() => expect(backlogColumn().style.width).toBe("614px"));
  });

  it("a saved width that is not a number falls back to the default", async () => {
    localStorage.setItem("mnemo2.plans.backlogWidth", "wide");
    app.set({ ...fixtureState(), board: [] });
    render(PlansView);

    await screen.findByRole("region", { name: "Plans" });
    expect(backlogColumn().style.width).toBe("380px");
  });

  it("the arrow keys resize the backlog column and remember it", async () => {
    localStorage.setItem("mnemo2.plans.backlogWidth", "400");
    app.set({ ...fixtureState(), board: [] });
    render(PlansView);

    await screen.findByRole("region", { name: "Plans" });
    const splitter = screen.getByRole("button", { name: "Resize backlog" });
    expect(backlogColumn().style.width).toBe("400px");

    await fireEvent.keyDown(splitter, { key: "ArrowLeft" });
    expect(backlogColumn().style.width).toBe("424px");
    expect(localStorage.getItem("mnemo2.plans.backlogWidth")).toBe("424");

    await fireEvent.keyDown(splitter, { key: "ArrowRight" });
    expect(backlogColumn().style.width).toBe("400px");
    expect(localStorage.getItem("mnemo2.plans.backlogWidth")).toBe("400");
  });
});
