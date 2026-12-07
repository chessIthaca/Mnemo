# How much does curated memory change the lead's decisions?

Date: 2026-12-07  
Plan: 6e81be98, step 2 (research; nothing in Mnemo's behaviour changes)  
Inputs: `scripts/memory_value.py` (step 1), `.coding/analysis/2026-12-07-curated-memory-value-data.json`, `.coding/analysis/2026-12-07-curated-memory-value-sample.jsonl` (40 events, seed 20261207).  
Why: backlog 98514101, after the review of "The bitter lesson for agent memory". That article found that curated notes help weak models but barely move strong ones. Before relaxing Mnemo's memory nudges for the Opus lead, we wanted numbers.

## Headline

| Question | Answer |
|---|---|
| Share of recall events that changed a lead decision (judged, n = 40) | **12.5%** (5/40). Another 3 events (7.5%) changed only memory upkeep, so 20% changed anything. |
| ... explicit `memory_search` (n = 20) | **20%** (4/20); 30% including upkeep |
| ... automatic plan_create recall (n = 20) | **5%** (1/20); 10% including upkeep; 1 misleading |
| Mechanical hit-use rate (all 2,624 hits) | 8.0% of hits; 36% of events have at least one "used" hit |
| Proxy quality against the judged sample | precision ~25%, recall ~40% per hit |
| Written-record re-read rate | 40% (92/232), but only **3** re-reads came in a later session |
| Live records that never appear in any hit list | 63% (977/1,546) |
| Recall cost | ~1.02 M characters (~255 k tokens) over 2 long sessions; ~650 tokens per event |
| Recommendation | **(c)**: keep the explicit search before plan_create, trim the automatic RECALLED CONTEXT block, narrow the plan-close write nudge, and re-measure once cross-session history exists. |

**Coverage limit.** Only 4 of the 9 sources contain recall events (Mnemo 6d1645e6 and 375ecf48, FactoryGame 37069de9 and eee6421b), because older Claude Code transcripts are gone. 388 of the 399 events come from two very long sessions (11.5 k and 20.7 k messages). Every cross-session number below (later-session re-reads, never-recalled share) is therefore a bound, not a steady-state rate.

**Sample size.** 40 events give roughly ±15 points at 95% confidence, and each 20-event arm gives about ±18-20 points. The explicit-vs-auto difference (20% vs 5%) points one way but is not statistically settled.

## 1. Question and method

The question: when the lead (Claude Code, Opus) runs `memory_search`, or reads the RECALLED CONTEXT that `plan_create` appends, does the hit change what it plans, dispatches or decides? And are the records it is nudged to write ever read again?

Definitions (fixed in the plan, implemented by `scripts/memory_value.py`):

- **Recall event:** one `memory_search` call (explicit), or one RECALLED CONTEXT block in a `plan_create` answer (auto), with its hit list.
- **Hit used (mechanical proxy):** a later assistant text or tool_use input in the same session repeats the hit's uuid or its first 8 characters, its knowledge file path, or its title without the type prefix (an exact substring of at least 25 characters, or the whole title if shorter). A Read of the file also counts. Tool results are excluded, and so are hits the lead itself wrote within the previous 5 messages (self-echo).
- **Written record re-read:** a record written in session S appears as a hit in a later session, or later in S at least 50 messages on.
- **Judged impact** (this step, on the 40-event sample):
  - *changed*: the lead's next plan, dispatch, brief or decision differs because of the hit (it cites the hit, adopts its constraint, or avoids its known bug);
  - *confirmed*: the hits are on topic and consistent with what the lead was already doing, with no visible change;
  - *ignored*: the hits are off topic or play no visible part;
  - *misleading*: a hit was stale or wrong and was acted on, or had to be corrected.
  - I also tag *upkeep*: the hit changed only memory maintenance (a `memory_supersede` or `memory_amend` of the hit itself), not a product decision. Upkeep events are reported separately so they don't inflate "changed".

Judging rules applied: an action that clearly follows a hit's content counts as changed even without a citation. A `[cites moved paths]` hit the lead had to work around would count as misleading; no sampled event showed that.

Limits of the proxy and of the judging:

- **The proxy window is the rest of the session.** In sessions of 11-20 k messages, a title or id often recurs thousands of messages later for unrelated reasons. Sampled examples: E2 r6 matched 15,130 messages later, E8 r3 40,600 later, and E12 r7 and E17 r3 at message 58,731 for recalls at 33,965 and 44,987. This is the main source of false positives.
- **Plan records are cited by board plan id, not record uuid.** E7's lead cites "plan 97f26f80", which is hit r5 (PLAN record 016568a8). The proxy can't see that.
- **Paraphrases and truncations miss.** E1 cites "DECISION: the menu is one 548 x 424 size", which is shorter than the 25-character title fragment the proxy needs. E6 names the requirements "'Power phase' and 'Generator fuel and energy'" without the exact `power-grid/...` title. E24 reads the HOW file through a glob (`cat .coding/knowledge/how/*make-a-new-machine-model*`).
- **The judging window is short.** The sample carries the next 6 assistant messages only, and their thinking is not in the transcript (most texts are empty). A hit that shaped the lead's reasoning without leaving a trace in those 6 messages is labelled confirmed or ignored. Judged "changed" is therefore a lower bound, but only a mild one: the 6 messages always include the next plan, dispatch or brief.

## 2. Mechanical numbers (data JSON)

Recall events: 399 (264 explicit, 135 auto); 393 have hits; 6 return zero hits.

| Project / kind | Events |
|---|---:|
| FactoryGame explicit | 166 |
| FactoryGame auto | 98 |
| Mnemo explicit | 98 |
| Mnemo auto | 37 |

Hits: 2,624 counted (3 self-echo excluded); 6.58 per event; 1,095 distinct ids.

| Hit use by | Hits | Used | Rate |
|---|---:|---:|---:|
| All | 2,624 | 210 | 8.0% |
| Rank 1-3 | 1,161 | 129 | 11.1% |
| Rank 4+ | 1,463 | 81 | 5.5% |
| Explicit | 2,190 | 180 | 8.2% |
| Auto | 434 | 30 | 6.9% |
| DECISION | 300 | 43 | 14.3% |
| HOW | 354 | 43 | 12.2% |
| SPEC | 463 | 40 | 8.6% |
| BUG | 493 | 33 | 6.7% |
| PLAN | 912 | 51 | 5.6% |
| REVIEW | 39 | 0 | 0% |
| other (untyped) | 63 | 0 | 0% |
| Mnemo | 1,048 | 100 | 9.5% |
| FactoryGame | 1,576 | 110 | 7.0% |

| Events with at least one used hit | Events | With a used hit | Rate |
|---|---:|---:|---:|
| All | 393 | 142 | 36.1% |
| Explicit | 258 | 114 | 44.2% |
| Auto | 135 | 28 | 20.7% |

I checked the lead's reading of step 1 against the JSON, and every figure matches: 8% overall, 11% / 5.5% by rank, DECISION 14%, HOW 12%, PLAN 5.6%, REVIEW 0%, 36% / 44% / 21% of events, 63% never recalled, 40% re-read with 3 in a later session. PLAN records are 35% of all hits but have the lowest use rate of any substantial type.

## 3. Judged sample

### Per event

| # | Kind | Project | Label | Reason |
|---|---|---|---|---|
| 0 | explicit | FG | ignored | bug search for unfinished-building right click; hits are turbine/belt bugs; the lead searches again |
| 1 | explicit | FG | **changed** | plan context cites "DECISION: the menu is one 548 x 424 size" as the page size to fill |
| 2 | explicit | FG | ignored | belt-slope query; lead reads `belt_pose` code; the proxy's 2 "used" hits match 600 and 15 k messages later |
| 3 | explicit | FG | confirmed | pipe slope plans on topic; lead goes on to code search and plan_list |
| 4 | auto | FG | ignored | fluid-flow DECISION recalled after the gauge plan; lead moves to the next plan |
| 5 | explicit | FG | confirmed | steam-generator records on topic; lead explains the coal cost from code |
| 6 | explicit | FG | **changed** | hits name the power-grid "Power phase" and "Generator fuel and energy" requirements; lead reads exactly those and cites them in the plan |
| 7 | explicit | FG | **changed** | hit r5 is the plan that removed the fuel bar; the new plan cites it as "since plan 97f26f80" |
| 8 | auto | FG | confirmed | recalls the always-full generator plan the new plan already builds on |
| 9 | auto | FG | confirmed | recalls the half-rate coal plan; dispatch unchanged |
| 10 | auto | FG | **changed** | brief adds "use a storage as the target" so the arms' half-fill rule (hit r1) and the pick-only-what-it-takes rule (hit r2) don't hide the bug |
| 11 | auto | FG | ignored | progression and research-point records; lead goes on to the lamp plan |
| 12 | explicit | FG | ignored | "magical realm" query finds nothing on point; lead records the user's answers |
| 13 | explicit | FG | confirmed | hit r1 is the plan being dispatched; proxy "use" is the plan title in the agent prompt |
| 14 | auto | FG | confirmed | earlier monster-art plans; briefs follow the new plan |
| 15 | explicit | FG | **changed** | brief points the worker at `world/turrets.rs` ("how missiles fly and strike") as the projectile pattern, from hits r2/r8 |
| 16 | auto | FG | confirmed | r2 is the lead's own DECISION (self-echo); dispatch as planned |
| 17 | auto | FG | ignored | unrelated plans; lead reads a different decision file |
| 18 | auto | FG | confirmed | the flaky-test BUG record was already cited in the plan before the recall |
| 19 | auto | FG | upkeep | old pollution-ranking DECISION recalled; lead writes the new ranking and reaches for `memory_supersede` |
| 20 | auto | FG | ignored | raider/turret records; the regen/arrows/rebuild dispatches don't use them |
| 21 | auto | FG | ignored | scenery-fingerprint HOW etc.; proxy match 750 messages later |
| 22 | auto | FG | confirmed | SPEC "client-side actors" matches the plan's premise; no change |
| 23 | auto | FG | ignored | beetles, pause and environment-light plans for a day/night plan |
| 24 | explicit | FG | confirmed | lead reads the HOW file for the art pipeline (proxy missed the glob Read); next plan step not in window |
| 25 | auto | FG | confirmed | fluid-flow DECISION and four-pumps plan echo the brief's "keep the flow model untouched" |
| 26 | explicit | FG | confirmed | LOD DECISION on topic; lead reads `frozen.rs` and `detail.rs` |
| 27 | explicit | Mnemo | ignored | "No prior record of this bug" (a correct negative) |
| 28 | auto | Mnemo | confirmed | agent-worker plans and BUG c6ab9008 on topic; dispatch as planned |
| 29 | auto | Mnemo | confirmed | Memory-tab records on topic; dispatch as planned |
| 30 | explicit | Mnemo | confirmed | Laya/kNN records; lead reads `route_knn.rs`; the proxy's 5 "used" hits are supersedes 9.5 k messages later |
| 31 | explicit | Mnemo | upkeep | the decision search finds stale Laya records; lead supersedes r1 and r2 |
| 32 | explicit | Mnemo | upkeep | the bug search finds the Laya sidecar BUG; lead supersedes it as obsolete |
| 33 | auto | Mnemo | confirmed | spec-convention records on topic; dispatch as planned |
| 34 | auto | Mnemo | ignored | mutation-sweep records; lead turns to the ergo endpoint |
| 35 | auto | Mnemo | **misleading** | r1 is the lead's own BUG record, whose suggested fix "is wrong"; the lead amends it before going on |
| 36 | explicit | Mnemo | ignored | headless-Chromium bug hits; lead diagnoses from code and the installed browsers |
| 37 | explicit | Mnemo | confirmed | agent-worker BUG records on topic; lead reads `agent_watch.rs` |
| 38 | explicit | Mnemo | confirmed | same family of hits; lead reads `control.rs` and `lead_tools.rs` |
| 39 | explicit | Mnemo | ignored | close-time drift query; hits off topic; lead reads the spec requirement directly |

### Counts

| Label | Explicit (20) | Auto (20) | All (40) |
|---|---:|---:|---:|
| changed | 4 (20%) | 1 (5%) | 5 (12.5%) |
| upkeep | 2 (10%) | 1 (5%) | 3 (7.5%) |
| confirmed | 8 (40%) | 10 (50%) | 18 (45%) |
| ignored | 6 (30%) | 7 (35%) | 13 (32.5%) |
| misleading | 0 | 1 (5%) | 1 (2.5%) |

By project: FactoryGame 27 events (5 changed, 1 upkeep, 12 confirmed, 9 ignored, 0 misleading); Mnemo 13 events (0 changed, 2 upkeep, 6 confirmed, 4 ignored, 1 misleading). Mnemo's sampled searches mostly hunted for prior bugs and found none on point, or found stale Laya records to retire.

**By record type of the hits that changed a decision** (7 hits in 5 events): PLAN 3 (E7, E10, E15), SPEC 3 (E6 x2, E15), DECISION 2 (E1, E10). No HOW or BUG hit changed a sampled decision. Of the 7 hits, only 3 are records the lead wrote under the write nudge (DECISION a5f41343, DECISION a081c1de, SPEC 0db7eda0). The other 4 are records Mnemo indexes without the lead's help: board plans and OpenSpec requirements.

**Upkeep and misleading hits:** DECISION 3 (E19, E31 x2), BUG 2 (E32, E35). These are curated records; the store spends lead turns maintaining itself.

**Auto recall arrives after the plan is written.** RECALLED CONTEXT is part of the `plan_create` answer, so the earliest it can act is the dispatch brief (E10 is the one case). 31 of its 65 sampled hits (48%) are PLAN records, often the plan's own predecessor or a sibling plan from the same day (E8, E9, E14, E16, E17).

Examples of "changed":

- E1: the plan for the Keys tab cites the menu-size DECISION and builds on its 548 x 424 page.
- E6: two `[unconfirmed]` OpenSpec requirement hits point the lead to the exact requirements it then reads and cites in the always-full-generator plan.
- E7: a PLAN hit identifies the earlier plan that removed the generator's fuel bar; the new plan names it as the cause.
- E10: the brief steers the regression test around the arms' half-fill rule, which came from a PLAN and a DECISION hit.
- E15: the brief tells the worker to copy the mana-missile code in `turrets.rs`, the subject of hits r2 and r8.

The one "misleading" example, E35: an automatically recalled BUG record (written by the lead the same day) carried a suggested fix that a probe had disproved, so the lead amended it before going on. Nothing wrong was dispatched. No sampled `[cites moved paths]` hit was acted on; E0 and E13 carried such hits and the lead ignored them.

### Mechanical proxy against the judgement

Per hit: of the 232 sampled hits, the proxy marks 24 used; I judge 15 used (drawn on in this event's follow-up).

| | Judged used | Judged not used |
|---|---:|---:|
| Proxy used | 6 | 18 |
| Proxy not used | 9 | 199 |

- **Precision ~25%** (6/24). Of the 18 false positives, 15 are rest-of-session matches hundreds to tens of thousands of messages later (E2, E4, E8, E12, E17, E21, E30 x5, E37, E38). E13 matches the plan's own title in the agent prompt. E7 r3 matches 3,000 messages later. E18 r1 was cited before the recall.
- **Recall ~40%** (6/15). The misses are a plan-id citation (E7), paraphrased requirement names (E6 x2), behaviour without a citation (E10 x2, E15 x2) and a glob Read (E24).
- Per event: the proxy flags 18 of 40 events, against 9 that I judge acted on (changed, upkeep or misleading). Precision ~33%, recall ~67%.

So the mechanical 8% hit-use rate is not a clean upper or lower bound. It overcounts late coincidental mentions and undercounts uncited use. The judged per-hit rate in the sample is 6.5% (15/232), close to it by accident.

## 4. Written records

| | Value |
|---|---:|
| Records written (memory_write 179, memory_supersede 36, memory_amend 17) | 232 |
| ... by type | DECISION 106, SPEC 51, HOW 38, BUG 13, other 24 |
| Re-read at all (later session, or 50+ messages later in the same session) | 92 (39.7%) |
| ... in a later session | **3** (1.3%) |
| ... later in the same session | 89 |
| Re-read and then "used" by the proxy | 22 (24% of re-read; 9.5% of written) |
| Median messages to first same-session re-read | 836 |
| Re-read share by type | BUG 8/13, HOW 17/38, DECISION 42/106, SPEC 15/51, other 10/24 |

Live records in both knowledge stores: 1,546 (1,767 files). **977 (63%) never appear in any hit list**: SPEC 70%, DECISION 64%, BUG 60%, HOW 59%.

Reading:

- Nearly all re-reads are within the same long session. The write nudge's purpose, carrying knowledge across sessions, is almost unobserved: 3 events, all from short sessions. That reflects the coverage limit more than it measures the nudge.
- Many same-session re-reads are the lead finding records in order to supersede or amend them. The "other" type (amendments) is re-read 10 of 24 times, and three of the 40 sampled events are this kind of upkeep.
- 63% never recalled is an upper bound on "dead" records, because only four sessions were searched. But two long sessions with 388 recall events and 2,600 hits never surfaced most of the store.

## 5. Comparison: session_search and history_query

| Tool | Calls | Used (proxy) | Rate |
|---|---:|---:|---:|
| session_search | 14 | 4 | 29% |
| history_query | 0 | 0 | - |
| memory_search (explicit, event level) | 258 | 114 | 44% |

For session_search, the proxy counts a call as used when a later lead message repeats a worker id, a `#seq` reference or a quoted 25+ character line from the answer. That is a different and looser test than the memory proxy, so the two rates are not comparable. With 14 calls and no history_query use at all, the lossless-history route the article favours has hardly been tried here, so this data cannot say whether it would beat curated recall. It does say that the lead almost never chooses it on its own.

## 6. Cost

| Session | Recall events | Recall answer chars | ~Tokens (chars / 4) | Messages |
|---|---:|---:|---:|---:|
| Mnemo 6d1645e6 | 132 | 399,228 | 99,807 | 11,536 |
| Mnemo 375ecf48 | 3 | 9,863 | 2,465 | 166 |
| FactoryGame 37069de9 | 256 | 589,730 | 147,432 | 20,741 |
| FactoryGame eee6421b | 8 | 22,348 | 5,587 | 912 |
| **Total** | 399 | 1,021,169 | 255,292 | |

- That is about 2,560 characters (~640 tokens) per event. From the sample, an explicit `memory_search` answer averages ~3,200 characters (~800 tokens). A RECALLED CONTEXT block averages ~1,040 characters (~260 tokens).
- These counts are the tokens written into the context once. In a long session each block is then re-read from the prompt cache on every later turn until compaction, so the real input-token cost is a multiple of this. It is still small next to the code reads in the same sessions.
- Writes have their own cost: 232 write calls, plus the upkeep turns seen in the sample, plus the drift and "unconfirmed" upkeep of 1,546 live records.

The direct token cost of recall is modest. Its larger cost is attention: about 6.6 hits per event, of which about 1 in 15 is drawn on.

## 7. Recommendation: (c)

**Threshold reasoning.** Take ~15% of events changing a decision as the bar below which a recall step is mostly cost. On that bar:

- **Explicit `memory_search` before planning or diagnosing: keep it.** 20% of sampled explicit searches changed the plan or brief (another 10% drove upkeep), with none misleading. The 95% range is wide (roughly 6-44%), but the point estimate clears the bar. A correct "no prior record" (E27) also has value that this metric doesn't count. Cost is ~800 tokens per call.
- **Automatic RECALLED CONTEXT in plan_create: trim it.** 1 of 20 changed anything (5%, range roughly 0-25%). It arrives after the plan is written, and half its hits are PLAN records that are the plan's own lineage or already cited. It is cheap (~260 tokens), so removing it saves little. Trimming it to what can still change a dispatch keeps E10's kind of win at a lower noise level.
- **The plan-close write nudge: narrow it, don't drop it.** Of the hits that changed sampled decisions, 4 of 7 came from records the lead didn't write (board plans, OpenSpec requirements). Most lead-written SPEC records duplicate OpenSpec, and 70% of them are never recalled. Cross-session evidence for the nudge is too thin to judge (3 later-session re-reads), so removing it outright would be a guess. Narrowing it to DECISION/HOW/BUG content that the spec, the plan and the repo cannot show matches what did change decisions (E1, E10).
- Not (a), because the auto block and the duplicate SPEC/PLAN writes are measurably low-yield. Not (b), because nothing here measured worker briefs. Injecting records into briefs is a separate experiment, and E10 and E15 suggest the lead already does this by hand when a record matters.

Follow-up plans, as backlog-ready text (not implemented here):

1. **Trim plan_create's RECALLED CONTEXT to what can still change a dispatch.**  
   Why: plan 6e81be98 found that only 1 of 20 sampled automatic recalls changed anything. The block arrives after the plan is written, and 48% of its hits are PLAN records, often the plan's own predecessor.  
   What: in the plan_create answer, list at most 3 hits of type DECISION, HOW or BUG. Skip PLAN records, OpenSpec requirements the plan already names, any record whose id or title appears in the plan text, and records the lead wrote in the same session. If nothing is left, omit the block.  
   Acceptance: a plan whose context cites a DECISION by title gets no RECALLED CONTEXT line for it; a plan matching only PLAN records gets no block; the explicit `memory_search` answer is unchanged.

2. **Narrow the lead's plan-close write nudge to what only memory can hold.**  
   Why: plan 6e81be98 found that board plans and OpenSpec requirements supplied 4 of the 7 hits that changed sampled decisions, without any lead write. 70% of live SPEC records are never recalled, and only 3 of 232 written records were re-read in a later session.  
   What: at plan close, nudge for a DECISION, HOW or BUG record only when the plan made a choice, found a procedure or fixed a bug that its spec delta, plan text and code don't already state. Never nudge for SPEC records when the plan has spec deltas, since OpenSpec indexes those. Keep `memory_write` available for anything else.  
   Acceptance: closing a plan with spec deltas and no recorded decision produces no write nudge; closing a bug_fixing plan still nudges for its BUG record.

3. **Re-measure curated memory with cross-session history and a tighter proxy.**  
   Why: plan 6e81be98 could only see 4 sessions with recall events, so later-session re-reads (3) and never-recalled records (63%) are bounds. The proxy's rest-of-session window gave ~25% precision.  
   What: keep the lead's Claude Code transcripts for the measurement period (Claude Code's transcript cleanup period is a user setting; ask the user). After about 4 weeks or 10 lead sessions, re-run `scripts/memory_value.py` with the hit-use window limited to the next 50 messages, and with board plan ids counted as citations of PLAN records. Judge a fresh 40-event sample per arm, with the explicit and auto arms each sized for ±10 points if the decision hinges on it.  
   Acceptance: a dated report with later-session re-read counts from at least 10 sessions, and the same judged labels for both arms.

## Notes for the lead: step 1 is correct to spec, but the proxy is weak

Nothing in step 1 is wrong against its spec: the numbers match the definitions and the lead's reading. Two properties of the specified proxy limit what it can tell us, and the follow-up should fix them:

- the use window is the rest of the session, which in 10-20 k message sessions turns late, unrelated mentions into "use";
- PLAN records are cited by board plan id, which the proxy doesn't match.

Step 1's script and data were not modified.
