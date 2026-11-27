import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ArtifactsView,
  ArtifactView,
  SchemaList,
  SchemaSummary,
  SpecsConfig,
  SpecsStatus,
  SpecsTransport,
  ValidateOutput,
} from "../lib/specsSettings";
import { app } from "../lib/store";
import { fixtureState } from "../test/fixtures";
import SpecsPage from "./SpecsPage.svelte";

/**
 * SpecsPage — the schema list, the fork/activate flow, the artifact template
 * editor, the project config and the status panel. The transport is faked;
 * these tests prove the user-facing choices: activating a schema moves the
 * Active badge, forking selects the new project copy for editing, a refused
 * template save keeps the edit, a schema that failed to load is never offered
 * as a picker option, the status report and validate output render, and the
 * project context saves with its artifact rules.
 */

/** One schema summary of the list. */
function schema(over: Partial<SchemaSummary> & { name: string }): SchemaSummary {
  const { name, ...rest } = over;
  return {
    name,
    reference: `schemas/${name}/schema.yaml`,
    description: "",
    origin: "project",
    path: `.coding/openspec/schemas/${name}/`,
    artifacts: ["proposal", "tasks"],
    warnings: [],
    error: null,
    ...rest,
  };
}

/** One artifact of the template editor. */
function artifact(id: string, templateText: string): ArtifactView {
  return {
    id,
    generates: `openspec/changes/<change>/${id}.md`,
    template: `${id}.md`,
    instruction: `Write the ${id}.`,
    requires: [],
    template_text: templateText,
  };
}

/** The artifact editor's view for one schema. */
function view(name: string, origin: string, artifacts: ArtifactView[]): ArtifactsView {
  return { name, reference: `schemas/${name}/schema.yaml`, origin, description: "", artifacts };
}

/** A transport over an in-memory schema list, with spies on every command. */
function makeTransport() {
  const builtin = schema({ name: "spec-driven", origin: "built-in", path: "builtin/spec-driven" });
  const project = schema({ name: "team", description: "This project's copy" });
  const broken = schema({ name: "broken", error: "schema.yaml will not parse" });
  let list: SchemaList = { schemas: [builtin, project, broken], active: "spec-driven", active_error: null };
  const artifactSets: Record<string, ArtifactsView> = {
    "spec-driven": view("spec-driven", "built-in", [artifact("proposal", "Built-in proposal template")]),
    team: view("team", "project", [artifact("proposal", "Project proposal template")]),
    "team-copy": view("team-copy", "project", [artifact("proposal", "Project proposal template")]),
  };
  const status = vi.fn(async (): Promise<SpecsStatus> => ({
    capabilities: [
      { name: "auth", requirements: 2, format_error: null },
      { name: "billing", requirements: 0, format_error: "delta spec has no requirements" },
    ],
    pending_plans: [{ plan_id: "plan-1", title: "Plan one", capabilities: ["auth"] }],
    openspec_cli: true,
  }));
  const listSchemas = vi.fn(async (): Promise<SchemaList> => structuredClone(list));
  const setActiveSchema = vi.fn(async (name: string): Promise<SchemaList> => {
    list = { ...list, active: name, active_error: null };
    return structuredClone(list);
  });
  const addSchema = vi.fn(async (source: string): Promise<SchemaList> => {
    list = { ...list, schemas: [...list.schemas, schema({ name: source })] };
    return structuredClone(list);
  });
  const forkSchema = vi.fn(async (from: string, to: string): Promise<SchemaList> => {
    void from;
    list = { ...list, schemas: [...list.schemas, schema({ name: to })] };
    artifactSets[to] = view(to, "project", [artifact("proposal", "Project proposal template")]);
    return structuredClone(list);
  });
  const readArtifacts = vi.fn(async (name: string): Promise<ArtifactsView> => {
    const found = artifactSets[name];
    if (!found) throw `no artifact set for ${name}`;
    return structuredClone(found);
  });
  const saveArtifact = vi.fn(
    async (
      name: string,
      id: string,
      template: string,
      instruction: string,
    ): Promise<ArtifactsView> => {
      void id;
      void template;
      void instruction;
      throw `The template for ${name} must keep its required headings.`;
    },
  );
  const readConfig = vi.fn(
    async (): Promise<SpecsConfig> => ({
      schema: "spec-driven",
      context: "Project context",
      rules: { tasks: ["Keep the review section."] },
      warnings: [],
    }),
  );
  const saveConfig = vi.fn(async (context: string, rules: Record<string, string[]>): Promise<SpecsConfig> => ({
    schema: "spec-driven",
    context,
    rules,
    warnings: [],
  }));
  const planPreview = vi.fn(async () => ({
    name: "spec-driven",
    reference: "schemas/spec-driven/schema.yaml",
    description: "",
    sections: [
      {
        id: "proposal",
        generates: "openspec/changes/<change>/proposal.md",
        requires: [],
        instruction: "Write the proposal.",
        template_text: "## Why",
        required_for_dispatch: true,
      },
    ],
    required: ["proposal"],
    worker_context: "Context for workers",
  }));
  const runValidate = vi.fn(async (): Promise<ValidateOutput> => ({
    exit_code: 0,
    stdout: "1 capability valid",
    stderr: "",
  }));
  const transport: SpecsTransport = {
    status,
    listSchemas,
    setActiveSchema,
    addSchema,
    forkSchema,
    readArtifacts,
    saveArtifact,
    readConfig,
    saveConfig,
    planPreview,
    runValidate,
  };
  return {
    transport,
    status,
    listSchemas,
    setActiveSchema,
    addSchema,
    forkSchema,
    readArtifacts,
    saveArtifact,
    readConfig,
    saveConfig,
    planPreview,
    runValidate,
  };
}

/** One schema row, found by its title (the picker options repeat the names). */
function schemaRow(name: string): HTMLElement {
  const rows = within(screen.getByRole("region", { name: "Schemas" })).getAllByRole("listitem");
  const row = rows.find(
    (candidate) => candidate.querySelector(".schema-title strong")?.textContent === name,
  );
  if (!row) throw new Error(`no schema row named ${name}`);
  return row;
}

/** Render the page and wait for the schema list to land. */
async function page() {
  const made = makeTransport();
  render(SpecsPage, { props: { transport: made.transport } });
  await screen.findByRole("region", { name: "Schemas" });
  return made;
}

/** The artifact editor's template textarea, once the artifact set has loaded. */
async function templateFor(id: string): Promise<HTMLTextAreaElement> {
  return (await screen.findByRole("textbox", { name: `Template for ${id}` })) as HTMLTextAreaElement;
}

beforeEach(() => {
  app.set(fixtureState());
});

describe("SpecsPage schemas", () => {
  it("activating a schema moves the Active badge and reports the new name", async () => {
    const made = await page();

    await fireEvent.click(within(schemaRow("team")).getByRole("button", { name: "Make active" }));

    await waitFor(() => expect(made.setActiveSchema).toHaveBeenCalledWith("team"));
    await waitFor(() => expect(within(schemaRow("team")).getByText("Active")).toBeTruthy());
    expect(within(schemaRow("spec-driven")).getByRole("button", { name: "Make active" })).toBeTruthy();
  });

  it("forking a schema selects the new project copy for editing", async () => {
    const made = await page();
    const before = await templateFor("proposal");
    expect(before.disabled, "the built-in schema is read-only until forked").toBe(true);

    await fireEvent.input(screen.getByRole("textbox", { name: "New schema name" }), {
      target: { value: "team-copy" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Fork to edit" }));

    await waitFor(() => expect(made.forkSchema).toHaveBeenCalledWith("spec-driven", "team-copy"));
    const picker = screen.getByRole("combobox", { name: "Schema to edit" }) as HTMLSelectElement;
    await waitFor(() => expect(picker.value).toBe("team-copy"));
    const template = await templateFor("proposal");
    expect(template.disabled, "a forked project copy is editable").toBe(false);
    await waitFor(() => expect(template.value).toBe("Project proposal template"));
  });

  it("a schema that fails to load is reported but never offered as a target", async () => {
    await page();

    const broken = schemaRow("broken");
    expect(broken.textContent).toContain("schema.yaml will not parse");
    expect(within(broken).queryByRole("button"), "an unloadable schema cannot be activated").toBeNull();

    const picker = screen.getByRole("combobox", { name: "Schema to edit" }) as HTMLSelectElement;
    expect(Array.from(picker.options).map((option) => option.value)).toEqual(["spec-driven", "team"]);
    const forkPicker = screen.getByRole("combobox", { name: "Schema to fork" }) as HTMLSelectElement;
    expect(Array.from(forkPicker.options).map((option) => option.value)).toEqual([
      "",
      "spec-driven",
      "team",
    ]);
  });
});

describe("SpecsPage artifact editor", () => {
  it("a refused save shows the reason inline", async () => {
    const made = await page();
    const picker = screen.getByRole("combobox", { name: "Schema to edit" }) as HTMLSelectElement;
    await fireEvent.change(picker, { target: { value: "team" } });
    const template = await templateFor("proposal");
    await waitFor(() => expect(template.value).toBe("Project proposal template"));

    await fireEvent.input(template, { target: { value: "Project proposal template, edited" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save artifact" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("must keep its required headings");
    expect(made.saveArtifact).toHaveBeenCalledWith(
      "team",
      "proposal",
      "Project proposal template, edited",
      "Write the proposal.",
    );
  });

  it("a refused artifact save keeps the editor and shows the error", async () => {
    await page();
    const picker = screen.getByRole("combobox", { name: "Schema to edit" }) as HTMLSelectElement;
    await fireEvent.change(picker, { target: { value: "team" } });
    const template = await templateFor("proposal");
    await waitFor(() => expect(template.value).toBe("Project proposal template"));

    await fireEvent.input(template, { target: { value: "Typed template" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save artifact" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("must keep its required headings");
    const kept = screen.getByRole("textbox", { name: "Template for proposal" }) as HTMLTextAreaElement;
    expect(kept.value).toBe("Typed template");
    expect((screen.getByRole("button", { name: "Save artifact" }) as HTMLButtonElement).disabled).toBe(false);
  });
});

describe("SpecsPage status and config", () => {
  it("a reload keeps the unsaved context edit", async () => {
    const first = makeTransport();
    const { rerender } = render(SpecsPage, { props: { transport: first.transport } });
    const context = (await screen.findByRole("textbox", { name: "Project context" })) as HTMLTextAreaElement;
    await waitFor(() => expect(context.value).toBe("Project context"));
    await fireEvent.input(context, { target: { value: "My unsaved context" } });

    const second = makeTransport();
    second.readConfig.mockResolvedValue({
      schema: "spec-driven",
      context: "Changed elsewhere",
      rules: {},
      warnings: [],
    });
    await rerender({ transport: second.transport });
    await waitFor(() => expect(second.readConfig).toHaveBeenCalled());
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect((screen.getByRole("textbox", { name: "Project context" }) as HTMLTextAreaElement).value).toBe(
      "My unsaved context",
    );
    expect((screen.getByRole("button", { name: "Save context and rules" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("opens with the saved project context and rules", async () => {
    await page();
    const context = screen.getByRole("textbox", { name: "Project context" }) as HTMLTextAreaElement;
    await waitFor(() => expect(context.value).toBe("Project context"));
    expect((await screen.findByRole("textbox", { name: "Rule 1 artifact id" }) as HTMLInputElement).value).toBe("tasks");
    expect((screen.getByRole("textbox", { name: "Rules for tasks" }) as HTMLTextAreaElement).value).toBe(
      "Keep the review section.",
    );
    expect((screen.getByRole("button", { name: "Save context and rules" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("reports capability health, pending spec changes and a validate run", async () => {
    const made = await page();
    const region = screen.getByRole("region", { name: "Specs status" });

    expect(within(region).getByText("auth — 2 requirements")).toBeTruthy();
    expect(within(region).getByText("billing — delta spec has no requirements")).toBeTruthy();
    expect(within(region).getByText("Plan one (auth)")).toBeTruthy();

    await fireEvent.click(within(region).getByRole("button", { name: "Run openspec validate" }));

    await waitFor(() => expect(made.runValidate).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(within(region).getByText("openspec validate exited with success")).toBeTruthy(),
    );
    expect(within(region).getByText("1 capability valid")).toBeTruthy();
  });

  it("saves the typed project context with its artifact rules", async () => {
    const made = await page();
    const context = screen.getByRole("textbox", { name: "Project context" }) as HTMLTextAreaElement;
    await fireEvent.input(context, { target: { value: "Updated context" } });
    await fireEvent.click(screen.getByRole("button", { name: "Add rule" }));
    await fireEvent.input(await screen.findByRole("textbox", { name: "Rule 1 artifact id" }), {
      target: { value: "tasks" },
    });
    await fireEvent.input(await screen.findByRole("textbox", { name: "Rules for tasks" }), {
      target: { value: "Keep the review section." },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Save context and rules" }));

    await waitFor(() =>
      expect(made.saveConfig).toHaveBeenCalledWith("Updated context", {
        tasks: ["Keep the review section."],
      }),
    );
  });
});
