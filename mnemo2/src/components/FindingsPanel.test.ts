import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { actions } from "../lib/store";
import type { Finding, Worker } from "../lib/types";
import { fixtureState } from "../test/fixtures";
import FindingsPanel from "./FindingsPanel.svelte";

/**
 * FindingsPanel — the lead review's findings on one worker. These tests prove
 * the four ways a lead closes a finding: a tiny fix submits the old and new
 * text, closing with evidence needs and sends a reason, a wontfix keeps and
 * sends its written justification, and a finding without a file can still be
 * closed with evidence. They also prove the fixer note that replaces the
 * actions while a worker fixes one finding, and the banner once every finding
 * is closed.
 */

/** One finding with sensible defaults. */
function finding(over: Partial<Finding> & { id: string }): Finding {
  const { id, ...rest } = over;
  return {
    id,
    severity: "high",
    title: "The test pins a whole prompt",
    detail: "A prompt change no behaviour depends on fails this test.",
    file: "mnemo2/src/components/Thing.test.ts",
    line: 42,
    status: "open",
    ...rest,
  };
}

/** A worker carrying the given findings, in review. */
function workerWith(findings: Finding[], over: Partial<Worker> = {}): Worker {
  const base = fixtureState().workers.find((candidate) => candidate.id === "ana");
  if (!base) throw new Error("the fixture team has no ana");
  return { ...base, status: "in_review", findings, fixerFindingId: undefined, ...over };
}

/** Render the panel for one worker. */
function panel(worker: Worker): void {
  render(FindingsPanel, { props: { worker } });
}

beforeEach(() => {
  vi.restoreAllMocks();
});

describe("FindingsPanel close forms", () => {
  it("the tiny fix submits the old and new text and closes its form", async () => {
    const fix = vi.spyOn(actions, "fixFinding").mockResolvedValue(undefined);
    panel(workerWith([finding({ id: "f1", title: "Pin the label" })]));

    await fireEvent.click(screen.getByRole("button", { name: "Fix tiny finding: Pin the label" }));
    const oldText = screen.getByRole("textbox", { name: "Existing text" }) as HTMLTextAreaElement;
    const newText = screen.getByRole("textbox", { name: "Replacement" }) as HTMLTextAreaElement;
    const apply = screen.getByRole("button", { name: "Apply review_fix" }) as HTMLButtonElement;
    expect(apply.disabled, "an empty fix is not submittable").toBe(true);

    await fireEvent.input(oldText, { target: { value: "expect(label)" } });
    await fireEvent.input(newText, { target: { value: "expect(label).toBe('x')" } });
    expect(apply.disabled).toBe(false);

    await fireEvent.input(newText, { target: { value: "expect(label)" } });
    expect(apply.disabled, "an unchanged replacement is not a fix").toBe(true);
    await fireEvent.input(newText, { target: { value: "expect(label).toBe('x')" } });
    await fireEvent.click(apply);

    await waitFor(() =>
      expect(fix).toHaveBeenCalledWith("ana", "f1", "expect(label)", "expect(label).toBe('x')"),
    );
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Existing text" })).toBeNull());
  });

  it("closing with evidence needs a reason, and works for a finding with no file", async () => {
    const resolve = vi.spyOn(actions, "resolveFinding").mockResolvedValue(undefined);
    panel(workerWith([finding({ id: "f2", file: "", title: "No file named" })]));

    await fireEvent.click(screen.getByRole("button", { name: "Close with evidence" }));
    const reason = screen.getByRole("textbox", { name: "Verification evidence" }) as HTMLTextAreaElement;
    const close = screen.getByRole("button", { name: "Close fixed" }) as HTMLButtonElement;
    expect(close.disabled, "an empty evidence is not submittable").toBe(true);

    await fireEvent.input(reason, { target: { value: "commit abc123, cargo test green" } });
    await fireEvent.click(close);

    await waitFor(() =>
      expect(resolve).toHaveBeenCalledWith(
        "ana",
        "f2",
        "fixed",
        "commit abc123, cargo test green",
        null,
      ),
    );
    await waitFor(() =>
      expect(screen.queryByRole("textbox", { name: "Verification evidence" })).toBeNull(),
    );
  });

  it("a wontfix keeps the typed justification and sends it", async () => {
    const wontfix = vi.spyOn(actions, "wontfixFinding").mockResolvedValue(undefined);
    panel(workerWith([finding({ id: "f3" })]));

    await fireEvent.click(screen.getByRole("button", { name: "Wontfix" }));
    const reason = screen.getByRole("textbox", { name: "Written justification" }) as HTMLTextAreaElement;
    const confirm = screen.getByRole("button", { name: "Confirm wontfix" }) as HTMLButtonElement;
    expect(confirm.disabled).toBe(true);

    const justification = "The schema deliberately pins the tool name; it is a public contract.";
    await fireEvent.input(reason, { target: { value: justification } });
    expect(reason.value, "the typed reason stays in the form").toBe(justification);
    await fireEvent.click(confirm);

    await waitFor(() => expect(wontfix).toHaveBeenCalledWith("ana", "f3", justification));
    await waitFor(() =>
      expect(screen.queryByRole("textbox", { name: "Written justification" })).toBeNull(),
    );
  });
});

describe("FindingsPanel other actions", () => {
  it("Route to worker hands that one finding to a fixer", async () => {
    const spawn = vi.spyOn(actions, "spawnFixer").mockResolvedValue(undefined);
    panel(workerWith([finding({ id: "f1", title: "First" }), finding({ id: "f2", title: "Second" })]));

    await fireEvent.click(screen.getByRole("button", { name: "Spawn fixer: Second" }));

    await waitFor(() => expect(spawn).toHaveBeenCalledWith("ana", "f2"));
    expect(spawn).toHaveBeenCalledTimes(1);
  });

  it("Cancel closes an open form without sending anything", async () => {
    const wontfix = vi.spyOn(actions, "wontfixFinding").mockResolvedValue(undefined);
    panel(workerWith([finding({ id: "f1" })]));

    await fireEvent.click(screen.getByRole("button", { name: "Wontfix" }));
    await fireEvent.input(screen.getByRole("textbox", { name: "Written justification" }), {
      target: { value: "never mind" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(screen.queryByRole("textbox", { name: "Written justification" })).toBeNull();
    expect(wontfix).not.toHaveBeenCalled();
  });
});

describe("FindingsPanel worker state", () => {
  it("the fixer note replaces the actions for the tracked finding only", () => {
    panel(
      workerWith(
        [finding({ id: "f1", title: "Being fixed" }), finding({ id: "f2", title: "Waiting" })],
        { status: "fixing", fixerFindingId: "f1" },
      ),
    );

    expect(screen.getByText(/The tracked worker is fixing this finding/)).toBeTruthy();
    expect(screen.getByText(/The worker is fixing another finding/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Fix tiny finding: Being fixed" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Fix tiny finding: Waiting" })).toBeNull();
  });

  it("the closed banner and the resolution lines report every finding closed", () => {
    panel(
      workerWith([
        finding({
          id: "f1",
          title: "Fixed by commit",
          status: "fixed",
          fixCommit: "abc123",
          evidence: "cargo test green",
        }),
        finding({
          id: "f2",
          title: "Justified",
          status: "wontfix",
          justification: "Public contract",
        }),
      ]),
    );

    expect(screen.getByText("0 open")).toBeTruthy();
    expect(screen.getAllByText(/abc123/).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/cargo test green/).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/Public contract/).length).toBeGreaterThan(0);
    expect(screen.getByText(/Review closed · every finding is fixed or justified/)).toBeTruthy();
  });

  it("an empty review says no findings were recorded", () => {
    panel(workerWith([]));
    expect(screen.getByText("No findings recorded for this worker.")).toBeTruthy();
    expect(screen.getByText("0 open")).toBeTruthy();
  });
});
