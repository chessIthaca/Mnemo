// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The app-side policy factory (job 2b, step 2b.2): implements the kernel's
//! [`AgentPolicyFactory`](crate::agent::policy::AgentPolicyFactory) —
//! building each agent's [`WorkflowPolicy`] and registering the app-owned
//! tools (ask_user + the backlog trio) onto the loop's registry. The backlog
//! wiring (the store + the UI notifier) lives here as inherent setters so
//! the kernel never names the app's wiring types at the trait (master-spec
//! :255-258; the D5 register pattern: kernel-called, app-owned).

use std::sync::Arc;
use tokio::sync::Mutex;

use crate::agent::policy::{
    AgentPolicyFactory, KernelError, PolicyBuildCtx, PolicyBuildResult, PolicyFactoryCtx,
};
use crate::app::backlog::BacklogStore;
use crate::app::plan_board::PlanBoard;
use crate::app::tool::workflow::ask_user::AskUserTool;
use crate::app::tool::workflow::backlog::{BacklogAddTool, BacklogListTool, BacklogStatusTool};
use crate::app::tool::workflow::board::{
    PlanAbandonTool, PlanBackfillSpecTool, PlanCreateTool, PlanListTool, PlanShowTool,
    PlanSpecFindingTool, PlanStepDoneTool, PlanUpdateTool, SpecHygieneTool, SpecOwnersTool,
};
use crate::app::tool::workflow::plan::{
    AbandonPlanTool, CompleteStepTool, CreatePlanTool, CurrentPlanTool, FinishTool, UpdatePlanTool,
};
use crate::app::tool::workflow::skill::{
    AbandonSkillTool, SkillCreateTool, SkillEndTool, SkillReloadTool, SkillStartTool,
};
use crate::app::workflow::Workflow;
use crate::app::workflow_policy::{WorkflowPolicy, TEAM_HIDDEN_TOOLS};
use crate::tool::ToolRegistry;

/// The shared backlog wiring handed to every `backlog_add` tool: the store
/// handle (the SAME `Arc` the Tauri `backlog_*` commands lock) plus the
/// optional UI notifier the app layer injects so agent adds emit
/// `backlog://changed` live. Relocated here from the kernel factory (2b.2).
struct BacklogWiring {
    store: Arc<Mutex<BacklogStore>>,
    on_changed: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The app-side policy factory: builds [`WorkflowPolicy`] per agent and
/// registers the app-owned tools. Production wires it at startup
/// (`set_policy_factory` on the kernel factory); the kernel test helpers
/// wire it so factory-built agents keep the 2a-era semantics.
pub struct WorkflowPolicyFactory {
    backlog: std::sync::RwLock<Option<BacklogWiring>>,
    /// The shared wiring the plan/skill tools carry (2b.3: the registrations
    /// moved here from the kernel factory — the factory state they consumed
    /// moves with them).
    memory: Option<Arc<dyn crate::memory::MemoryStoreTrait>>,
    knowledge: Option<Arc<crate::memory::knowledge::KnowledgeStore>>,
    codegraph: Option<Arc<crate::codegraph::CodeGraph>>,
    reviews_dir: std::path::PathBuf,
    skills: Option<Arc<crate::app::skill::SkillLibrary>>,
    /// Tools the lead must refuse outright (Mnemo2 blocks `spawn_agent`).
    blocked_tools: Vec<String>,
    /// The Mnemo2 TeamLead wiring (`with_team_lead`); `None` = Classic.
    team_lead: Option<TeamLeadWiring>,
}

/// The TeamLead mode's host wiring (`.coding/design/mnemo2.md` Phase 6).
#[derive(Clone)]
pub struct TeamLeadWiring {
    /// The lead's read-only view of its team.
    pub ledger: Arc<dyn crate::app::team_ledger::TeamLedger>,
    /// The plans the lead runs in parallel.
    pub board: Arc<PlanBoard>,
}

impl WorkflowPolicyFactory {
    pub fn new(
        memory: Option<Arc<dyn crate::memory::MemoryStoreTrait>>,
        knowledge: Option<Arc<crate::memory::knowledge::KnowledgeStore>>,
        codegraph: Option<Arc<crate::codegraph::CodeGraph>>,
        reviews_dir: std::path::PathBuf,
        skills: Option<Arc<crate::app::skill::SkillLibrary>>,
    ) -> Self {
        Self {
            backlog: std::sync::RwLock::new(None),
            memory,
            knowledge,
            codegraph,
            reviews_dir,
            skills,
            blocked_tools: Vec::new(),
            team_lead: None,
        }
    }

    /// Add outright tool vetoes for every policy this factory builds.
    pub fn with_blocked_tools(mut self, blocked: Vec<String>) -> Self {
        self.blocked_tools = blocked;
        self
    }

    /// Build every policy in the Mnemo2 TeamLead mode: a free tool surface,
    /// the plan-board tools instead of the classic plan tools and
    /// `spawn_agent` (both unregistered and refused), the board head text,
    /// and turn-end Stop.
    pub fn with_team_lead(
        mut self,
        ledger: Arc<dyn crate::app::team_ledger::TeamLedger>,
        board: Arc<PlanBoard>,
    ) -> Self {
        self.blocked_tools
            .extend(TEAM_HIDDEN_TOOLS.iter().map(|name| name.to_string()));
        self.team_lead = Some(TeamLeadWiring { ledger, board });
        self
    }

    /// Wire in the shared backlog store that backs the `backlog_add` tool.
    ///
    /// Called once by the IPC layer at startup with the SAME
    /// `Arc<tokio::sync::Mutex<BacklogStore>>` the `backlog_*` commands use,
    /// so agent adds and UI mutations serialize through one mutex and can
    /// never clobber each other. The wiring slot also carries an optional
    /// UI notifier injected later via
    /// [`set_backlog_notifier`](Self::set_backlog_notifier) so agent adds
    /// emit `backlog://changed` live. Only affects agents built **after**
    /// this call (the tool is read per `build`), so the IPC layer sets it
    /// before building the main agent. Also omitted in console mode
    /// (`-console`): no store is opened there, so the tool is not registered
    /// (review finding 7).
    /// The skill-library handle (2b.3): the IPC's `enter_skill` reads it
    /// app→app — the kernel factory's skills surface retired with the
    /// registration move.
    pub fn skills_handle(&self) -> Option<Arc<crate::app::skill::SkillLibrary>> {
        self.skills.clone()
    }

    pub fn set_backlog(&self, store: Arc<Mutex<BacklogStore>>) {
        *self.backlog.write().expect("backlog lock poisoned") = Some(BacklogWiring {
            store,
            on_changed: None,
        });
    }

    /// Wire the UI notifier into the backlog wiring: after every successful
    /// agent-side `backlog_add`, the callback fires so the app layer can
    /// emit `backlog://changed` and the Backlog tab updates live. No-op when
    /// no store is wired (the IPC layer calls
    /// [`set_backlog`](Self::set_backlog) first, before this).
    pub fn set_backlog_notifier(&self, on_changed: Arc<dyn Fn() + Send + Sync>) {
        let mut slot = self.backlog.write().expect("backlog lock poisoned");
        if let Some(wiring) = slot.as_mut() {
            wiring.on_changed = Some(on_changed);
        }
    }
}

impl Default for WorkflowPolicyFactory {
    fn default() -> Self {
        Self::new(None, None, None, std::path::PathBuf::new(), None)
    }
}

impl AgentPolicyFactory for WorkflowPolicyFactory {
    fn create_workflow(
        &self,
        plans_dir: &std::path::Path,
        is_subagent: bool,
    ) -> Arc<dyn crate::agent::workflow_handle::AgentWorkflowHandle> {
        // 2b.3: the workflow construction moved kernel→app — the app owns
        // the type and every app-side fact from the point of construction.
        // The Subagent state stamp rides the app-side spawn path
        // (enter_subagent_state after load_latest, post-build — the spawner
        // downcasts app→app through as_any_arc); the build-time bool exists
        // for 2c's builder to stamp at construction and stays false for
        // today's build path.
        let mut workflow = crate::app::workflow::Workflow::new(plans_dir);
        // Fresh per-agent workflow — load the latest plan from disk so a
        // newly-spawned agent resumes an in-flight plan. The `let _ =` is
        // intentional: a fresh/empty plans dir legitimately has no plan to
        // load (the kernel's pre-2b.3 comment, carried verbatim).
        let _ = workflow.load_latest();
        if is_subagent {
            workflow.enter_subagent_state();
        }
        Arc::new(Arc::new(tokio::sync::Mutex::new(workflow)))
    }

    fn build_policy(&self, ctx: &PolicyFactoryCtx) -> Result<PolicyBuildResult, KernelError> {
        // The kernel hands the loop's workflow handle back through the
        // neutral trait (2b.3); the app factory recovers its concrete
        // lockable Arc via as_any_arc — an app→app cast, the legal
        // direction. A mismatch means the kernel changed what it passes —
        // fail loudly rather than silently.
        let any_arc = ctx.workflow.as_any_arc();
        let workflow = any_arc
            .downcast_ref::<Arc<Mutex<Workflow>>>()
            .expect("the kernel hands the policy factory the workflow it built")
            .clone();
        // The concrete policy stays app-side; the tail attach rides the
        // returned closure (the 2a.6 loop back-ref — idempotent OnceLock,
        // the first attach wins).
        let mut policy = WorkflowPolicy::new(workflow).with_blocked_tools(self.blocked_tools.clone());
        if let Some(wiring) = &self.team_lead {
            policy = policy.with_team_lead(wiring.clone());
        }
        let policy = Arc::new(policy);
        let concrete: Arc<WorkflowPolicy> = Arc::clone(&policy);
        Ok(PolicyBuildResult {
            policy,
            attach_loop: Box::new(move |loop_weak| concrete.attach_loop(loop_weak)),
        })
    }

    fn register_tools(&self, registry: &mut ToolRegistry, ctx: &PolicyBuildCtx) {
        // 2b.3: the plan/skill registrations moved here from the kernel
        // factory (the kernel never names the app tool types). The concrete
        // workflow recovers app→app via as_any_arc — the tools hold the
        // concrete; every kernel consumer rides the trait's opaque
        // representations.
        let workflow = ctx
            .workflow
            .as_any_arc()
            .downcast_ref::<Arc<Mutex<Workflow>>>()
            .expect("the kernel hands the policy factory the workflow it built")
            .clone();
        let mut create = CreatePlanTool::new(workflow.clone());
        if let Some(store) = &self.memory {
            create = create.with_memory(store.clone());
        }
        registry.register(Box::new(create));
        // The harness-run verify handle rides the plan-step tick (the
        // cost-saving chain's verification item): a successful skeleton
        // complete_step runs `[general.verify]`'s command and appends the
        // compact evidence note — no model roundtrip spent deciding to run.
        let mut complete_step =
            CompleteStepTool::new(workflow.clone()).with_step_verify(ctx.step_verify.clone());
        // The budget layer's evidence row (backlog a25a5323): with the store
        // wired, a successful verification records its outcome in the
        // `spend_events` ledger for the per-plan cost report.
        if let Some(store) = &self.memory {
            complete_step = complete_step.with_memory(store.clone());
        }
        registry.register(Box::new(complete_step));
        registry.register(Box::new(UpdatePlanTool::new(workflow.clone())));
        // abandon_plan supersedes the abandoned plan's lingering crash
        // markers when the memory store is wired (Phase 4 hygiene — mirrors
        // finish's marker supersede; see AbandonPlanTool::with_memory).
        let mut abandon = AbandonPlanTool::new(workflow.clone());
        if let Some(store) = &self.memory {
            abandon = abandon.with_memory(store.clone());
        }
        registry.register(Box::new(abandon));
        // finish is the only path from Reviewing → Complete, gated on a review
        // report under .coding/reviews/ (the closing sequence's exit gate).
        // The reviews dir is the factory's main-derived path (NOT the per-agent
        // workflow's plans_dir) so a per-agent plans dir doesn't redirect it.
        // Phase 4: the finish hook also auto-captures the PLAN:/BUG: digests
        // (memory) and gates bug_fixing regression tests on the code graph.
        let mut finish = FinishTool::new(workflow.clone(), self.reviews_dir.clone());
        if let Some(store) = &self.memory {
            finish = finish.with_memory(store.clone());
        }
        // The knowledge-file backing: the BUG: capture lands in a knowledge
        // file (the truth) instead of an authored row — same store-derived
        // path as the memory tools' backing.
        if let Some(knowledge) = &self.knowledge {
            finish = finish.with_knowledge(knowledge.clone());
        }
        // A root-spec agent's finish gate validates regression tests against
        // the worktree's graph (the spec's), not the factory's.
        let finish_graph = match ctx.root.as_ref() {
            Some(spec) => spec.codegraph.clone(),
            None => self.codegraph.clone(),
        };
        if let Some(graph) = &finish_graph {
            finish = finish.with_codegraph(graph.clone());
        }
        registry.register(Box::new(finish));
        // current_plan is a read-only query (available in every state, like
        // ask_user + memory tools) so the agent can recover when disoriented
        // about which stacked plan is active.
        // current_plan reads the plan file for THIS agent's workflow stack —
        // the build's plans dir (main dir, per-agent dir, or worktree dir),
        // not the factory's main dir (a worktree agent must see its own
        // plans, not the main agent's).
        registry.register(Box::new(CurrentPlanTool::new(
            workflow.clone(),
            ctx.plans_dir.clone(),
        )));
        // The Mnemo2 lead's plan board (the classic plan tools above are
        // unregistered for it in `finalize_tools`).
        if let Some(wiring) = &self.team_lead {
            let board = &wiring.board;
            registry.register(Box::new(SpecOwnersTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanCreateTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanUpdateTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanShowTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanListTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanStepDoneTool::new(
                Arc::clone(board),
                Arc::clone(&wiring.ledger),
            )));
            registry.register(Box::new(PlanSpecFindingTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanBackfillSpecTool::new(
                Arc::clone(board),
                Arc::clone(&wiring.ledger),
            )));
            registry.register(Box::new(SpecHygieneTool::new(Arc::clone(board))));
            registry.register(Box::new(PlanAbandonTool::new(Arc::clone(board))));
        }
        // ask_user is always available (not gated by ToolFilter — like memory
        // tools) so the agent can ask a question in any workflow state. The
        // pause is driven from dispatch, not the tool's execute().
        registry.register(Box::new(AskUserTool::new()));
        // backlog_add shares the app's one store handle (the same Arc the
        // IPC backlog commands lock) — the sanctioned agent write path to
        // the user's backlog (.coding/backlog.jsonl is protected from the
        // file tools). The optional on_changed notifier (wired by the IPC
        // layer via set_backlog_notifier) fires after each add so the
        // Backlog tab updates live. Omitted entirely when no store is
        // wired (tests / NeedsProject).
        if let Some(wiring) = self.backlog.read().expect("backlog lock poisoned").as_ref() {
            registry.register(Box::new(BacklogAddTool::new(
                Arc::clone(&wiring.store),
                wiring.on_changed.clone(),
            )));
            // backlog_status — same wiring; changes status through the same
            // guarded transition table the harness uses (see the tool docs).
            registry.register(Box::new(BacklogStatusTool::new(
                Arc::clone(&wiring.store),
                wiring.on_changed.clone(),
            )));
            // backlog_list — read-only query; needs no notifier (it never
            // mutates). Safe for read-only reviewers (their strict allow-list
            // names it): querying the backlog is allowed, modifying it is not.
            registry.register(Box::new(BacklogListTool::new(Arc::clone(&wiring.store))));
        }
        // The skill tools (2b.3: moved from the kernel factory). The
        // authoring tool gets the AGENT's sandbox (a root-spec agent gets
        // its worktree's), so skill_create obeys the same path policy the
        // file tools do: the link-free creation ladder + the `.coding/`
        // hardlink guard. A worktree agent therefore cannot author into
        // another tree's skills dir — by design, mirroring every other
        // write.
        if let Some(skills) = &self.skills {
            registry.register(Box::new(SkillStartTool::new(
                workflow.clone(),
                Arc::clone(skills),
            )));
            registry.register(Box::new(SkillEndTool::new(workflow.clone())));
            registry.register(Box::new(AbandonSkillTool::new(workflow.clone())));
            registry.register(Box::new(SkillReloadTool::new(Arc::clone(skills))));
            registry.register(Box::new(SkillCreateTool::new(
                Arc::clone(skills),
                ctx.sandbox.clone(),
            )));
        }
    }

    fn finalize_tools(&self, registry: &mut ToolRegistry) {
        for name in &self.blocked_tools {
            registry.unregister(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::policy::{AgentPolicyFactory, GateVerdict, PolicyFactoryCtx};
    use crate::tool::agent::sandbox::Sandbox;

    /// Build one agent's registry through the factory, plus the temp root it is
    /// scoped to. The workflow is the real app workflow, so a tool recovers the
    /// same handle production hands it.
    fn built(
        factory: &WorkflowPolicyFactory,
    ) -> (ToolRegistry, std::sync::Arc<Mutex<Workflow>>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let plans_dir = dir.path().join("plans");
        let workflow = std::sync::Arc::new(Mutex::new(Workflow::new(&plans_dir)));
        let ctx = PolicyBuildCtx {
            agent_id: None,
            project_root: dir.path().to_path_buf(),
            plans_dir,
            root: None,
            sandbox: Sandbox::new(dir.path()).unwrap(),
            step_verify: crate::agent::step_verify::StepVerifyHandle::new(
                std::sync::Arc::new(std::sync::RwLock::new(Default::default())),
                std::sync::Arc::new(std::sync::RwLock::new(Default::default())),
            ),
            workflow: crate::app::workflow::as_handle(std::sync::Arc::clone(&workflow)),
        };
        let mut registry = ToolRegistry::new();
        factory.register_tools(&mut registry, &ctx);
        factory.finalize_tools(&mut registry);
        (registry, workflow, dir)
    }

    fn classic_factory() -> WorkflowPolicyFactory {
        WorkflowPolicyFactory::new(None, None, None, std::path::PathBuf::new(), None)
    }

    #[test]
    fn policy_factory_registers_create_and_complete_step_tools() {
        let (registry, _, _dir) = built(&classic_factory());
        for name in [
            "create_plan",
            "complete_step",
            "update_plan",
            "abandon_plan",
            "finish",
            "current_plan",
            "ask_user",
        ] {
            assert!(
                registry.get(name).is_some(),
                "{name} must be registered by the factory"
            );
        }
        // Without a board wiring the classic plan tools are the surface: the
        // board's own tools are the TeamLead's, not the classic agent's.
        assert!(registry.get("plan_create").is_none());
    }

    #[test]
    fn policy_factory_without_a_backlog_store_omits_backlog_add() {
        // Console mode / NeedsProject: no store is wired, so no backlog tool is
        // registered at all — the agent cannot mutate a backlog nobody holds.
        let (registry, _, _dir) = built(&classic_factory());
        for name in ["backlog_add", "backlog_status", "backlog_list"] {
            assert!(
                registry.get(name).is_none(),
                "{name} must be absent without a backlog store"
            );
        }

        // With a store the same three appear: the gate is the wiring, not a
        // blanket veto.
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Mutex::new(BacklogStore::open(
            dir.path().join("backlog.jsonl"),
        )));
        let factory = classic_factory();
        factory.set_backlog(store);
        let (registry, _, _dir) = built(&factory);
        for name in ["backlog_add", "backlog_status", "backlog_list"] {
            assert!(
                registry.get(name).is_some(),
                "{name} must be registered once a store is wired"
            );
        }
    }

    #[tokio::test]
    async fn team_lead_policy_blocks_spawn_agent_and_the_classic_plan_tools() {
        let dir = tempfile::tempdir().unwrap();
        let board = std::sync::Arc::new(PlanBoard::new(
            dir.path().join("plans"),
            dir.path().join("reviews"),
        ));
        let ledger = std::sync::Arc::new(crate::app::team_ledger::fake::FakeLedger::passing());
        let factory = classic_factory()
            .with_team_lead(ledger, board)
            .with_blocked_tools(vec!["spawn_agent".to_string()]);

        let workflow = std::sync::Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
        let ctx = PolicyFactoryCtx {
            agent_id: None,
            project_root: dir.path().to_path_buf(),
            plans_dir: dir.path().join("plans"),
            workflow: crate::app::workflow::as_handle(workflow),
            prompt: None,
        };
        let policy = factory.build_policy(&ctx).expect("team-lead policy builds").policy;

        // spawn_agent and every classic single-plan tool is refused, each with
        // the message that points at the board — the lead cannot run an
        // untracked worker or bypass the plan board.
        for name in [
            "spawn_agent",
            "create_plan",
            "update_plan",
            "complete_step",
            "finish",
            "abandon_plan",
            "current_plan",
        ] {
            match policy.gate_call(name, &serde_json::json!({})).await {
                GateVerdict::Deny { message } => assert!(
                    message.contains("plan_create") || message.contains("team_dispatch"),
                    "{name} denial must point at the supported path: {message}"
                ),
                GateVerdict::Allow => panic!("{name} must be refused for the TeamLead"),
                _ => panic!("{name} must be refused for the TeamLead"),
            }
        }
        // The board tools the lead is meant to use stay allowed.
        for name in ["plan_create", "plan_step_done", "team_dispatch"] {
            assert!(
                matches!(
                    policy.gate_call(name, &serde_json::json!({})).await,
                    GateVerdict::Allow
                ),
                "{name} must be allowed for the TeamLead"
            );
        }
    }
}
