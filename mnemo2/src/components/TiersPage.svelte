<script lang="ts">
  import { ArrowDown, ArrowUp, X } from "@lucide/svelte";
  import { untrack } from "svelte";
  import type { EndpointDetailDto, SettingsTransport, TiersDto } from "../lib/settingsEngine";
  import { allSpecs, cloneTiers, errorText, moveItem, priceOfSpec } from "../lib/settingsState";
  import {
    fallbackText,
    HINT_CHOICES,
    hintChoiceOf,
    hintShown,
    learnedText,
    modeForHintChoice,
    type HintChoice,
    type RoutingStatusWire,
    type RoutingTransport,
    type TiersTopControl,
  } from "../lib/routingSettings";
  import { trackUnsaved } from "../lib/unsavedEdits";

  /**
   * The Settings > Tiers page: the routing hint block at the top (a Show/Hide
   * control over the saved `[routing]` mode, the learned-step count and the
   * fallback tier), the five-rung ladder editor, and the collapsed "What the
   * lead sees" preview of the dispatch text. Only the ladder is saved by
   * hand — the hint saves on its own click.
   */
  let {
    transport,
    routingTransport,
    endpoints,
    tiers,
    ontiers,
  }: {
    transport: SettingsTransport | null;
    routingTransport: RoutingTransport | null;
    endpoints: EndpointDetailDto[];
    tiers: TiersDto;
    ontiers: (next: TiersDto) => void;
  } = $props();

  // ── The routing hint ────────────────────────────────────────────────────

  /** The saved mode plus the learned-step counts. */
  let topControl = $state<TiersTopControl | null>(null);
  /** The `[routing]` table (for the fallback tier). */
  let routingStatus = $state<RoutingStatusWire | null>(null);
  let loadError = $state("");
  let hintSaving = $state(false);
  let hintError = $state("");
  /** The saved mode: `off` until the first read lands. */
  const mode = $derived(topControl?.choice ?? "off");

  /** Save a card pick; a pick that keeps the saved mode writes nothing. */
  async function pickHint(choice: HintChoice): Promise<void> {
    const active = routingTransport;
    if (active === null || hintSaving) return;
    const target = modeForHintChoice(choice, mode);
    if (target === null) return;
    hintSaving = true;
    hintError = "";
    try {
      topControl = await active.saveTopControl(target);
    } catch (error) {
      hintError = errorText(error);
    } finally {
      hintSaving = false;
    }
  }

  // ── §7.2 The ladder ────────────────────────────────────────────────────

  /** The editable ladder — seeded from the loaded DTO once (a save writes it
   * back through `ontiers`, which hands the page the stored copy). */
  let draft = $state<TiersDto>(cloneTiers(untrack(() => tiers)));
  let ladderSaving = $state(false);
  let ladderError = $state("");
  let ladderSaved = $state(false);

  /** Every configured spec with its price, for the pickers and previews. */
  const specOptions = $derived(allSpecs(endpoints));

  function rungOf(id: string) {
    return draft.tiers.find((rung) => rung.id === id);
  }

  /** The rung an empty tier folds down to — its `resolves_to`, by id. */
  function foldTargetOf(id: string): string | null {
    const rung = rungOf(id);
    if (rung === undefined) return null;
    const target = rungOf(rung.resolves_to);
    return target?.name ?? rung.resolves_to;
  }

  /** Add a spec to a tier; ordered first-in, reorder with the arrows. */
  function addSpec(id: string, spec: string): void {
    const rung = rungOf(id);
    if (rung === undefined || spec === "" || rung.models.includes(spec)) return;
    rung.models.push(spec);
    ladderSaved = false;
  }

  /**
   * Remove a spec. The trivial tier cannot be emptied — it is the default
   * model every empty tier folds down to (the backend refuses the save
   * too; this keeps the draft coherent without waiting for the error).
   */
  function removeSpec(id: string, index: number): void {
    const rung = rungOf(id);
    if (rung === undefined) return;
    if (rung.id === "trivial" && rung.models.length === 1) return;
    rung.models.splice(index, 1);
    ladderSaved = false;
  }

  function moveSpec(id: string, index: number, delta: number): void {
    const rung = rungOf(id);
    if (rung === undefined) return;
    rung.models = moveItem(rung.models, index, delta);
    ladderSaved = false;
  }

  /** Write one rung's default effort; empty clears it back to the model default. */
  function setRungEffort(id: string, value: string): void {
    const rung = rungOf(id);
    if (rung === undefined) return;
    rung.effort = value.trim() === "" ? null : value.trim();
    ladderSaved = false;
  }

  /** The "Run as" choices: Mnemo's own models, or a Claude Code agent model. */
  const CLAUDE_AGENT_CHOICES: readonly { value: string; label: string }[] = [
    { value: "opus", label: "Claude Code agent — Opus" },
    { value: "sonnet", label: "Claude Code agent — Sonnet" },
    { value: "haiku", label: "Claude Code agent — Haiku" },
    { value: "fable", label: "Claude Code agent — Fable" },
  ];

  /** Write one rung's Run as choice; empty clears it back to Mnemo's models,
   * which also drops the agent effort (it only means something for an agent). */
  function setRungClaudeAgent(id: string, value: string): void {
    const rung = rungOf(id);
    if (rung === undefined) return;
    rung.claude_agent = value === "" ? null : value;
    if (value === "") rung.claude_agent_effort = null;
    ladderSaved = false;
  }

  /** The "Agent effort" choices, in the order the select offers them. */
  const CLAUDE_AGENT_EFFORT_CHOICES: readonly string[] = ["low", "medium", "high", "xhigh", "max"];

  /** Write one rung's Claude Code agent effort; empty clears it to the default. */
  function setRungClaudeAgentEffort(id: string, value: string): void {
    const rung = rungOf(id);
    if (rung === undefined) return;
    rung.claude_agent_effort = value === "" ? null : value;
    ladderSaved = false;
  }

  const ladderChanged = $derived(JSON.stringify(draft) !== JSON.stringify(tiers));

  /** Save the ladder; the lowest tier's model is required. */
  async function saveLadder(): Promise<void> {
    if (transport === null) return;
    const next = $state.snapshot(draft) as TiersDto;
    const trivial = next.tiers.find((rung) => rung.id === "trivial");
    if (trivial === undefined || trivial.models.length === 0) {
      ladderError = "The trivial tier must have a model — it is the default model the empty tiers fold down to.";
      ladderSaved = false;
      return;
    }
    ladderSaving = true;
    ladderError = "";
    ladderSaved = false;
    try {
      const stored = await transport.saveTiers(next);
      ontiers(stored);
      // The stored copy is the truth — a save that normalized a rung (say
      // `resolves_to`) must not leave the draft dirty against the new wire.
      draft = cloneTiers(stored);
      ladderSaved = true;
    } catch (error) {
      ladderError = errorText(error);
    } finally {
      ladderSaving = false;
    }
  }

  // ── §7.3 Dispatch text preview ──────────────────────────────────────────

  /** `spec ($in/$out)` — the same shape `team_dispatch` writes; a spec
   * without a price stands bare. */
  function modelWithPrice(spec: string): string {
    const found = specOptions.find((option) => option.spec === spec);
    if (found === undefined || found.input === null || found.output === null) return spec;
    return `${spec} ($${found.input}/$${found.output})`;
  }

  /**
   * The `tier` text `team_dispatch` shows the lead — generated from the
   * draft exactly as the backend generates it from the stored ladder:
   * id (name) - definition: models with prices, effort, escalation note,
   * Claude Code agent suffix; suggest and auto add the `auto` line.
   */
  const dispatchPreview = $derived.by(() => {
    const lines: string[] = [];
    for (const rung of draft.tiers) {
      const list =
        rung.models.length > 0
          ? rung.models.map((spec) => modelWithPrice(spec)).join(", ")
          : foldTargetOf(rung.id) !== null && rung.resolves_to !== rung.id
            ? `no model; folds down to ${rung.resolves_to}`
            : "no model";
      const effort = rung.effort === null || rung.effort === "" ? "" : `; effort ${rung.effort}`;
      const escalation = rung.role === "escalate" ? "; escalation only, never a first pick" : "";
      const claudeAgent = rung.claude_agent
        ? rung.claude_agent_effort
          ? `; runs as a Claude Code agent (${rung.claude_agent}, ${rung.claude_agent_effort} effort) when Claude Code leads`
          : `; runs as a Claude Code agent (${rung.claude_agent}) when Claude Code leads`
        : "";
      lines.push(`${rung.id} (${rung.name}) - ${rung.definition}: ${list}${effort}${escalation}${claudeAgent}`);
    }
    if (mode === "suggest" || mode === "auto") {
      lines.push("auto - pick from similar finished steps, else the fallback tier (never escalate)");
    }
    return lines.join("\n");
  });

  // ── Loading and leaving with unsaved edits ─────────────────────────────

  /** The transport the page loads with. */
  const activeTransport = $derived(routingTransport);

  /** Load the hint's two wires once per transport (the dialog keeps it open). */
  $effect(() => {
    const active = activeTransport;
    if (active === null) return;
    let cancelled = false;
    loadError = "";
    Promise.all([active.topControl(), active.routingStatus()])
      .then(([control, routing]) => {
        if (cancelled) return;
        topControl = control;
        routingStatus = routing;
      })
      .catch((error) => {
        if (!cancelled) loadError = errorText(error);
      });
    return () => {
      cancelled = true;
    };
  });

  /** Only the ladder's own edits hold the page: the hint saves on its own click. */
  trackUnsaved(() => ladderChanged);
</script>


<datalist id="effort-options">
  <option value="low"></option>
  <option value="medium"></option>
  <option value="high"></option>
</datalist>

<div class="tiers-page">
  <div class="tiers-scroll">
    {#if loadError}
      <p class="load-error" role="alert">{loadError}</p>
    {:else if routingTransport === null}
      <p class="load-note">Routing settings are available in the desktop app.</p>
    {/if}

    <!-- (a) The routing hint -->
    <section class="group" aria-label="Routing hint">
      <header>
        <h3>Routing hint</h3>
        <p class="micro">The lead picks each worker's tier. Mnemo compares a new step with finished ones and can say which tier similar steps needed.</p>
      </header>
      {#if topControl !== null}
        <p class="micro hint-line">{learnedText(topControl)}</p>
        <div class="choice-grid" role="radiogroup" aria-label="Show the routing hint">
          {#each HINT_CHOICES as entry (entry.choice)}
            <label class="choice-card" class:selected={hintChoiceOf(mode) === entry.choice}>
              <input
                type="radio"
                name="routing-hint"
                value={entry.choice}
                checked={hintChoiceOf(mode) === entry.choice}
                disabled={hintSaving}
                onchange={() => void pickHint(entry.choice)}
              />
              <span class="choice-title">{entry.title}</span>
              <span class="micro">{entry.blurb}</span>
            </label>
          {/each}
        </div>
        {#if hintShown(mode) && routingStatus !== null}
          <p class="micro hint-line">{fallbackText(routingStatus.settings)}</p>
        {/if}
        {#if hintError}<p class="section-error" role="alert">{hintError}</p>{/if}
      {/if}
    </section>

    <!-- (b) The ladder -->
    <section class="group" aria-label="Tier ladder">
      <header>
        <h3>Tier ladder</h3>
        <p class="micro">
          Five rungs, cheapest first — the order is fixed. Each tier has a name and a routing definition, an ordered model list and an optional effort. An empty tier folds down to the nearest tier below it; the trivial tier is the default model and cannot be empty.
        </p>
      </header>
      {#each draft.tiers as tier, index (tier.id)}
        <section class="tier-card" data-tier={tier.id} aria-label={`${tier.name} tier`}>
          <header class="tier-head">
            <label class="tier-name" for={`tier-name-${tier.id}`}>
              <span class="micro">Tier</span>
              <input id={`tier-name-${tier.id}`} bind:value={tier.name} spellcheck="false" />
            </label>
          </header>
          <label class="tier-definition" for={`tier-definition-${tier.id}`}>
            <span class="micro">Definition — what the lead reads this tier as</span>
            <textarea
              id={`tier-definition-${tier.id}`}
              bind:value={tier.definition}
              rows={2}
              spellcheck="false"
              placeholder="What kind of work runs on this tier"
            ></textarea>
          </label>
          <div class="model-list">
            {#each tier.models as spec, modelIndex (spec)}
              <div class="model-row">
                <code>{spec}</code>
                <span class="micro">{priceOfSpec(endpoints, spec)}</span>
                <span class="row-buttons">
                  <button
                    class="icon-button"
                    aria-label={`Move ${spec} up`}
                    disabled={modelIndex === 0}
                    onclick={() => moveSpec(tier.id, modelIndex, -1)}
                  >
                    <ArrowUp size={13} />
                  </button>
                  <button
                    class="icon-button"
                    aria-label={`Move ${spec} down`}
                    disabled={modelIndex === tier.models.length - 1}
                    onclick={() => moveSpec(tier.id, modelIndex, 1)}
                  >
                    <ArrowDown size={13} />
                  </button>
                  <button
                    class="icon-button"
                    aria-label={`Remove ${spec} from ${tier.name}`}
                    title={tier.id === "trivial" && tier.models.length === 1 ? "The trivial tier must keep a model" : undefined}
                    disabled={tier.id === "trivial" && tier.models.length === 1}
                    onclick={() => removeSpec(tier.id, modelIndex)}
                  >
                    <X size={13} />
                  </button>
                </span>
              </div>
            {/each}
            <select
              aria-label={`Add a model to ${tier.name}`}
              value=""
              onchange={(event) => {
                addSpec(tier.id, event.currentTarget.value);
                event.currentTarget.value = "";
              }}
            >
              <option value="">Add a model…</option>
              {#each specOptions as option (option.spec)}
                <option value={option.spec}>
                  {option.spec} — {option.input === null || option.output === null ? "no price" : `$${option.input}/$${option.output}`}
                </option>
              {/each}
            </select>
          </div>
          <div class="tier-foot">
            <label class="tier-effort" for={`tier-effort-${tier.id}`}>
              <span class="micro">Effort</span>
              <input
                id={`tier-effort-${tier.id}`}
                list="effort-options"
                value={tier.effort ?? ""}
                placeholder="model default"
                spellcheck="false"
                oninput={(event) => setRungEffort(tier.id, event.currentTarget.value)}
              />
            </label>
            {#if tier.role !== "escalate"}
              <div class="tier-run-as">
                <label class="micro" for={`tier-run-as-${tier.id}`}>Run as</label>
                <select
                  id={`tier-run-as-${tier.id}`}
                  value={tier.claude_agent ?? ""}
                  onchange={(event) => setRungClaudeAgent(tier.id, event.currentTarget.value)}
                >
                  <option value="">Mnemo models</option>
                  {#each CLAUDE_AGENT_CHOICES as option (option.value)}
                    <option value={option.value}>{option.label}</option>
                  {/each}
                </select>
              </div>
              {#if tier.claude_agent !== null}
                <div class="tier-agent-effort">
                  <label class="micro" for={`tier-agent-effort-${tier.id}`}>Agent effort</label>
                  <select
                    id={`tier-agent-effort-${tier.id}`}
                    value={tier.claude_agent_effort ?? ""}
                    onchange={(event) => setRungClaudeAgentEffort(tier.id, event.currentTarget.value)}
                  >
                    <option value="">Default</option>
                    {#each CLAUDE_AGENT_EFFORT_CHOICES as effort (effort)}
                      <option value={effort}>{effort}</option>
                    {/each}
                  </select>
                </div>
              {/if}
            {/if}
            {#if tier.id === "trivial"}
              <p class="micro hint">required: the default model</p>
            {:else if tier.role === "escalate"}
              <p class="micro hint">only after a lower tier failed</p>
            {:else if tier.models.length === 0}
              <p class="micro hint">uses {foldTargetOf(tier.id) ?? tier.resolves_to}'s model</p>
            {/if}
            {#if tier.role !== "escalate" && tier.claude_agent !== null}
              <p class="micro hint tier-run-as-hint">
                When Claude Code leads, this tier runs on your Claude Code agent, and Mnemo follows it through its transcript; the models above are used otherwise.
              </p>
            {/if}
          </div>
        </section>
      {/each}
      <div class="section-actions">
        {#if ladderError}<p class="section-error" role="alert">{ladderError}</p>{/if}
        {#if ladderSaved && !ladderChanged}<p class="section-note">Saved to endpoints.toml.</p>{/if}
        <div class="section-buttons">
          <button class="button button-quiet" disabled={ladderSaving || !ladderChanged} onclick={() => (draft = cloneTiers(tiers))}>
            Discard
          </button>
          <button class="button button-primary" disabled={ladderSaving || !ladderChanged} onclick={() => void saveLadder()}>
            {ladderSaving ? "Saving…" : "Save tiers"}
          </button>
        </div>
      </div>
    </section>

    <!-- (c) The dispatch text the lead sees -->
    <details class="quiet-details">
      <summary>What the lead sees</summary>
      <p class="micro">
        What `team_dispatch` tells the lead about the `tier` parameter — generated from the ladder above (the draft, not the stored copy, so edits preview before saving).
      </p>
      <pre class="preview">{dispatchPreview}</pre>
    </details>
  </div>
</div>

<style>
  .tiers-page { display: flex; min-height: 0; flex: 1; flex-direction: column; }
  .tiers-scroll { display: grid; flex: 1; grid-template-columns: minmax(0, 1fr); align-content: start; gap: 18px; padding: 18px 24px; overflow-y: auto; }
  .load-error { margin: 0; padding: 18px 24px; color: var(--danger); font-size: var(--text-body); overflow-wrap: anywhere; }
  .load-note { margin: 0; padding: 18px 24px; color: var(--muted); font-size: var(--text-body); }

  .group { display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; padding: 16px 18px; border: 1px solid var(--line); border-radius: 14px; background: var(--canvas); }
  .group header { display: grid; gap: 4px; }
  .group h3 { margin: 0; font-size: var(--text-body); font-weight: 650; }
  .micro { color: var(--muted); font-size: var(--text-meta); line-height: 1.45; }

  /* The routing hint */
  .choice-grid { display: grid; gap: 8px; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); }
  .choice-card { display: grid; gap: 4px; padding: 10px 12px; border: 1px solid var(--line); border-radius: 10px; background: var(--surface); cursor: pointer; align-content: start; }
  .choice-card.selected { border-color: var(--accent); box-shadow: var(--shadow-chip); }
  .choice-card input { justify-self: start; margin: 0; accent-color: var(--accent); }
  .choice-card:has(input:disabled) { opacity: 0.55; cursor: not-allowed; }
  .choice-title { font-weight: 650; font-size: var(--text-body); }
  .hint-line { margin: 0; }

  /* The ladder */
  .tier-card { display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; padding: 12px 14px; border: 1px solid var(--line); border-radius: 10px; background: var(--surface); }
  .tier-head { display: flex; align-items: center; gap: 10px; justify-content: space-between; }
  .tier-name { display: grid; gap: 2px; flex: 1; max-width: 320px; }
  .tier-name input { padding: 5px 8px; border: 1px solid var(--line); border-radius: 8px; background: var(--canvas); color: var(--ink); font-size: var(--text-body); }
  .tier-definition { display: grid; gap: 2px; }
  .tier-definition textarea { padding: 5px 8px; border: 1px solid var(--line); border-radius: 8px; background: var(--canvas); color: var(--ink); font-size: var(--text-body); resize: vertical; }
  .model-list { display: grid; gap: 4px; }
  .model-row { display: flex; align-items: center; gap: 10px; }
  .model-row code { font-size: var(--text-meta); overflow-wrap: anywhere; }
  .row-buttons { display: flex; gap: 4px; margin-left: auto; }
  .icon-button { display: inline-flex; padding: 3px; border: 0; border-radius: 6px; background: transparent; color: var(--muted); cursor: pointer; }
  .icon-button:hover:not(:disabled) { color: var(--ink); background: var(--canvas); }
  .icon-button:disabled { opacity: 0.35; cursor: not-allowed; }
  .model-list select { padding: 5px 8px; border: 1px dashed var(--line); border-radius: 8px; background: var(--canvas); color: var(--muted); font-size: var(--text-body); }
  .tier-foot { display: flex; align-items: end; gap: 14px; flex-wrap: wrap; }
  .tier-effort { display: grid; gap: 2px; }
  .tier-effort input { padding: 5px 8px; border: 1px solid var(--line); border-radius: 8px; background: var(--canvas); color: var(--ink); font-size: var(--text-body); }
  .tier-run-as { display: grid; gap: 2px; }
  .tier-run-as select { padding: 5px 8px; border: 1px solid var(--line); border-radius: 8px; background: var(--canvas); color: var(--ink); font-size: var(--text-body); }
  .tier-agent-effort { display: grid; gap: 2px; }
  .tier-agent-effort select { padding: 5px 8px; border: 1px solid var(--line); border-radius: 8px; background: var(--canvas); color: var(--ink); font-size: var(--text-body); }
  .tier-run-as-hint { flex-basis: 100%; }
  .hint { margin: 0; padding-bottom: 6px; }

  /* The dispatch text preview */
  .preview { margin: 0; padding: 10px 12px; border: 1px solid var(--line); border-radius: 10px; background: var(--canvas); font-size: var(--text-meta); white-space: pre-wrap; overflow-wrap: anywhere; }

  /* The collapsed quiet sections */
  .quiet-details { border: 1px dashed var(--line); border-radius: 14px; background: var(--canvas); padding: 10px 18px; }
  .quiet-details > summary { cursor: pointer; color: var(--muted); font-weight: 650; font-size: var(--text-body); }
  .quiet-details > :not(summary) { margin-top: 10px; }
  .section-actions { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
  .section-buttons { display: flex; gap: 8px; }
  .section-error { margin: 0; color: var(--danger); font-size: var(--text-meta); overflow-wrap: anywhere; }
  .section-note { margin: 0; color: var(--accent); font-size: var(--text-meta); }
</style>
