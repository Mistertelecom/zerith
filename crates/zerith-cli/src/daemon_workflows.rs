//! Workflows do `<raiz>/workflows.db` no `zerith daemon`: a cada ciclo roda o
//! agendador compartilhado (`zerith_workflows::scheduler::tick`), o mesmo do
//! app desktop, para a VPS executar os workflows desenhados no desktop.

use std::sync::Arc;
use std::thread::JoinHandle;

use zerith_core::{Paths, Settings};
use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client};
use zerith_runtime::{run_agent_turn, AgentOptions, TurnContext};
use zerith_security::{Mode, ModeHandle, Policy};
use zerith_sessions::{SessionSource, Store as SessionStore};
use zerith_tools::Registry;
use zerith_workflows::alert::ChannelAlerts;
use zerith_workflows::scheduler::{self, NoHooks, SchedulerState, TickOptions};
use zerith_workflows::{AiExecutor, DaemonStatus, NextRun, Store, WorkflowError};

use crate::headless::{provider_config, resolve_model};

const NO_AI: &str = "conta de IA não configurada neste servidor";

/// Executor de IA do daemon e do servidor HTTP: resolve conta/modelo de
/// `settings.toml`, env e cofre, com suporte tanto a `complete` simples quanto
/// ao loop completo de agente com ferramentas, MCP, skills e memória.
pub struct DaemonAiExecutor {
    paths: Paths,
}

impl DaemonAiExecutor {
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }

    fn settings(&self) -> Settings {
        Settings::load(&self.paths, None).settings
    }
}

fn merge_agent_system(agent: &mut zerith_core::agents::AgentDef, system: &str) {
    let sys = system.trim();
    if sys.is_empty() {
        return;
    }
    let base = agent.instructions.trim();
    if sys == base || (sys == "You are a helpful automation agent." && !base.is_empty()) {
        return;
    }
    if let Some((prefix, custom)) = sys.split_once("\n\nInstruções adicionais do nó:\n") {
        let custom = custom.trim();
        if base.is_empty() {
            agent.instructions = custom.to_string();
        } else if prefix.trim() != base {
            agent.instructions = sys.to_string();
        } else if !custom.is_empty() && !base.contains(custom) {
            agent.instructions = format!("{base}\n\nInstruções adicionais do nó:\n{custom}");
        }
    } else if base.is_empty() {
        agent.instructions = sys.to_string();
    } else if !base.contains(sys) {
        agent.instructions = format!("{base}\n\nInstruções adicionais do nó:\n{sys}");
    }
}

impl AiExecutor for DaemonAiExecutor {
    fn complete(
        &self,
        model: Option<&str>,
        system: &str,
        prompt: &str,
    ) -> zerith_workflows::Result<String> {
        let settings = self.settings();
        let ai_err = |e: String| WorkflowError::Ai(format!("{NO_AI}: {e}"));
        let cfg = provider_config(&settings).map_err(|e| ai_err(e.to_string()))?;
        let model = resolve_model(model.map(str::to_string), &settings, &cfg)
            .ok_or_else(|| WorkflowError::Ai(format!("{NO_AI} (nenhum modelo definido)")))?;
        let client = Client::new(cfg).map_err(|e| ai_err(e.to_string()))?;
        let req = ChatRequest::new(
            &model,
            vec![ChatMessage::system(system), ChatMessage::user(prompt)],
        )
        .max_tokens(4096)
        .temperature(0.2);
        client
            .complete(&req, &Cancel::default())
            .map(|c| c.text)
            .map_err(|e| WorkflowError::Ai(zerith_providers::explain::headline(&e)))
    }

    fn complete_agent_loop(
        &self,
        bot_name: Option<&str>,
        model: Option<&str>,
        system: &str,
        prompt: &str,
        max_turns: usize,
        tool_mode: &str,
    ) -> zerith_workflows::Result<String> {
        let ai_err = |e: String| WorkflowError::Ai(format!("{NO_AI}: {e}"));
        let mut settings = self.settings();
        let root = self.paths.root();
        let contrib = zerith_plugins::Library::open(&root.join("plugins"))
            .and_then(|l| l.contributions())
            .ok();
        if let Some(c) = &contrib {
            c.apply_hooks(&mut settings);
        }

        let cfg = provider_config(&settings).map_err(|e| ai_err(e.to_string()))?;
        let model_name = resolve_model(model.map(str::to_string), &settings, &cfg)
            .ok_or_else(|| WorkflowError::Ai(format!("{NO_AI} (nenhum modelo definido)")))?;
        let client = Client::new(cfg).map_err(|e| ai_err(e.to_string()))?;

        let workspace = std::env::current_dir()
            .ok()
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| root.to_path_buf());
        let db_path = self.paths.db();
        let store = SessionStore::open(&db_path).map_err(|e| WorkflowError::Ai(e.to_string()))?;

        let sec_mode = if tool_mode.eq_ignore_ascii_case("bypass") {
            settings.permissions.mode = "danger-full-access".to_string();
            Mode::Bypass
        } else {
            Mode::DontAsk
        };
        let policy = Policy::from_settings(&settings, &workspace)
            .map(|p| p.with_handle(ModeHandle::new(sec_mode)))
            .ok();

        let mut tools = Registry::new();
        let mut mcp = zerith_mcp::McpRegistry::load(&self.paths, Some(&workspace));
        if let Some(c) = &contrib {
            mcp.extend(c.mcp.iter().map(|(_, s)| s.clone()).collect());
        }
        let _ = mcp.register_into(&mut tools);
        let prompt = if mcp.is_empty() {
            prompt.to_string()
        } else {
            mcp.expand_mentions(prompt).0
        };

        let skills =
            zerith_skills::Library::open(self.paths.skills())
                .ok()
                .map(|l| match &contrib {
                    Some(c) => l.with_extra(c.skill_dirs()),
                    None => l,
                });
        let extra = contrib.as_ref().map(|c| c.agents.as_slice()).unwrap_or(&[]);
        let mut agent = bot_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|n| {
                zerith_core::agents::find_with_extra(&self.paths, Some(&workspace), extra, n)
            });
        if let Some(a) = agent.as_mut() {
            merge_agent_system(a, system);
        }

        let memory = SqliteMemory::open(&db_path).ok();
        let scope = Scope::workspace(&workspace);
        let sess_label = match bot_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => format!("@{b} · Loop Workflow"),
            None => "Workflow · Loop Agente".to_string(),
        };
        let session = store
            .create_session(&sess_label, SessionSource::Subagent)
            .map_err(|e| WorkflowError::Ai(e.to_string()))?;
        let _ = store.set_workspace(&session.id, &workspace.display().to_string());

        let full_prompt = if agent.is_none() && !system.trim().is_empty() {
            format!("[Instruções do bloco]\n{}\n\n{}", system.trim(), prompt)
        } else {
            prompt
        };

        let report = run_agent_turn(
            &store,
            &client,
            TurnContext {
                memory: memory.as_ref().map(|m| m as &dyn MemoryBackend),
                scope: Some(&scope),
                skills: skills.as_ref(),
                agent: agent.as_ref(),
                settings: Some(&settings),
                project_dir: Some(&workspace),
                no_project_instructions: false,
            },
            AgentOptions {
                tools: policy.is_some().then_some(&tools),
                policy: policy.as_ref(),
                max_steps: max_turns.clamp(1, 20),
                history: 4,
                spill_dir: Some(root.join("spill")),
                ..AgentOptions::default()
            },
            &session.id,
            &model_name,
            &full_prompt,
            &Cancel::default(),
            |_| {},
        )
        .map_err(|e| WorkflowError::Ai(e.to_string()))?;

        Ok(report.text)
    }

    fn resolve_bot(&self, bot_name: &str) -> Option<(Option<String>, String)> {
        zerith_core::agents::find(&self.paths, None, bot_name.trim())
            .filter(|a| !a.disabled)
            .map(|a| (a.model, a.instructions))
    }
}

/// O que o daemon mantém entre ciclos para os workflows.
pub struct WorkflowDaemon {
    root: std::path::PathBuf,
    store: Arc<Store>,
    ai: Arc<dyn AiExecutor>,
    state: SchedulerState,
    started_at_ms: i64,
}

impl WorkflowDaemon {
    pub fn open(paths: &Paths) -> zerith_workflows::Result<Self> {
        let root = paths.root().to_path_buf();
        Ok(Self {
            store: Arc::new(Store::open(&root.join("workflows.db"))?),
            ai: Arc::new(DaemonAiExecutor {
                paths: paths.clone(),
            }),
            state: SchedulerState::default(),
            started_at_ms: zerith_workflows::now_ms(),
            root,
        })
    }

    /// Um ciclo: dispara os workflows vencidos, grava o sinal de vida e
    /// devolve as threads iniciadas.
    pub fn cycle(&self, now_secs: i64) -> Vec<JoinHandle<()>> {
        // Fuso da VPS: setting `workflows.tz_offset_minutes`, senão `TZ`
        // (tabela de offsets fixos), senão horário local do sistema.
        let setting = self.store.setting(scheduler::TZ_OFFSET_KEY).ok().flatten();
        let tz =
            scheduler::server_tz_offset(setting.as_deref(), std::env::var("TZ").ok().as_deref());
        let opts = TickOptions {
            data_root: self.root.clone(),
            now_secs,
            tz_offset_minutes: tz,
            hooks: Arc::new(NoHooks),
            alerts: Some(Arc::new(ChannelAlerts)),
            skip_remote: false,
        };
        let handles =
            scheduler::tick(&self.store, &self.ai, &opts, &self.state).unwrap_or_else(|e| {
                eprintln!("zerith: erro ao verificar workflows: {e}");
                Vec::new()
            });
        if let Err(e) = self.write_status(now_secs, tz) {
            eprintln!("zerith: falha ao gravar status do daemon: {e}");
        }
        handles
    }

    fn write_status(&self, now_secs: i64, tz: Option<i32>) -> zerith_workflows::Result<()> {
        let active: Vec<_> = self
            .store
            .list_workflows()?
            .into_iter()
            .filter(|w| w.enabled)
            .collect();
        let mut fails = std::collections::BTreeMap::new();
        for w in &active {
            let n = scheduler::consecutive_failures(&self.store, &w.id)?;
            if n > 0 {
                fails.insert(w.id.clone(), n);
            }
        }
        self.store.set_daemon_status(&DaemonStatus {
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at_ms: self.started_at_ms,
            last_cycle_ms: zerith_workflows::now_ms(),
            hostname: zerith_workflows::hostname(),
            active_workflows: active.len(),
            next_run: scheduler::next_run(&active, now_secs, tz).map(|(workflow_id, secs)| {
                NextRun {
                    workflow_id,
                    at_ms: secs * 1000,
                }
            }),
            consecutive_failures: fails,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zerith_workflows::{NodeKind, Workflow, WorkflowEdge, WorkflowNode};

    fn node(id: &str, kind: NodeKind, config: serde_json::Value) -> WorkflowNode {
        WorkflowNode {
            id: id.into(),
            kind,
            label: id.into(),
            x: 0.0,
            y: 0.0,
            config,
        }
    }

    fn every_minute_wf(id: &str, second: WorkflowNode) -> Workflow {
        Workflow {
            alert: Default::default(),
            run_on: None,
            id: id.into(),
            name: id.into(),
            description: String::new(),
            icon: "workflow".into(),
            enabled: true,
            edges: vec![WorkflowEdge {
                id: "e".into(),
                from: "c".into(),
                to: second.id.clone(),
                branch: None,
            }],
            nodes: vec![
                node(
                    "c",
                    NodeKind::TriggerCron,
                    json!({"cron": "* * * * *", "tz_offset_minutes": 0}),
                ),
                second,
            ],
            created_at_ms: 0,
            updated_at_ms: 0,
            last_run_at_ms: None,
            last_status: None,
            bot_name: None,
        }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zerith-dwf-{tag}-{}-{}",
            std::process::id(),
            zerith_workflows::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn daemon_cycle_runs_due_workflow_from_workflows_db() {
        let dir = temp_root("cycle");
        let paths = Paths::with_root(&dir);
        let st = Store::open(&dir.join("workflows.db")).unwrap();
        let wf = every_minute_wf(
            "wf-vps",
            node("t", NodeKind::Transform, json!({"template": "ok"})),
        );
        st.save_workflow(&wf).unwrap();

        let d = WorkflowDaemon::open(&paths).unwrap();
        let t = 1_700_000_000;
        d.cycle(t).into_iter().for_each(|h| h.join().unwrap());
        assert!(d.cycle(t + 10).is_empty(), "mesmo minuto não repete");
        let runs = st.list_runs("wf-vps", 5).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "ok");

        let status = st.daemon_status().unwrap().expect("status gravado");
        assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(status.active_workflows, 1);
        assert!(status.last_cycle_ms >= status.started_at_ms);
        let next = status.next_run.unwrap();
        assert_eq!(next.workflow_id, "wf-vps");
        assert_eq!(next.at_ms, (t / 60 + 1) * 60_000);
        assert!(status.consecutive_failures.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_uses_server_tz_setting_for_triggers_without_tz() {
        let dir = temp_root("tz");
        let st = Store::open(&dir.join("workflows.db")).unwrap();
        let mut wf = every_minute_wf(
            "wf-8h",
            node("t", NodeKind::Transform, json!({"template": "ok"})),
        );
        wf.nodes[0].config = json!({"cron": "0 8 * * *"});
        st.save_workflow(&wf).unwrap();
        st.set_setting(scheduler::TZ_OFFSET_KEY, "-180").unwrap();
        let d = WorkflowDaemon::open(&Paths::with_root(&dir)).unwrap();
        // 11:00 UTC = 08:00 em Brasília.
        let t = 1_700_000_000;
        let at11 = t - t % 86_400 + 11 * 3600;
        d.cycle(at11).into_iter().for_each(|h| h.join().unwrap());
        assert_eq!(st.list_runs("wf-8h", 5).unwrap().len(), 1);
        let next = st.daemon_status().unwrap().unwrap().next_run.unwrap();
        assert_eq!(next.at_ms, (at11 + 86_400) * 1000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_status_counts_failures_of_broken_workflow() {
        let dir = temp_root("fail");
        let st = Store::open(&dir.join("workflows.db")).unwrap();
        let wf = every_minute_wf(
            "wf-ruim",
            node("s", NodeKind::Shell, json!({"command": "exit 3"})),
        );
        st.save_workflow(&wf).unwrap();
        let d = WorkflowDaemon::open(&Paths::with_root(&dir)).unwrap();
        let t = 1_700_000_000;
        for i in 0..2 {
            d.cycle(t + i * 60)
                .into_iter()
                .for_each(|h| h.join().unwrap());
        }
        d.cycle(t + 150);
        let status = st.daemon_status().unwrap().unwrap();
        assert_eq!(status.consecutive_failures.get("wf-ruim"), Some(&2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_agent_system_avoids_duplicate_instructions() {
        let mut agent = zerith_core::agents::AgentDef {
            name: "noc".into(),
            description: String::new(),
            model: None,
            effort: None,
            instructions: "Base NOC".into(),
            path: std::path::PathBuf::new(),
            layer: "user",
            tools: None,
            disallowed_tools: Vec::new(),
            permission_mode: None,
            max_turns: None,
            skills: Vec::new(),
            isolation: zerith_core::agents::Isolation::None,
            background: false,
            created_by_ai: false,
            disabled: false,
            icon: None,
            quick_prompts: Vec::new(),
        };
        merge_agent_system(&mut agent, "You are a helpful automation agent.");
        assert_eq!(agent.instructions, "Base NOC");
        merge_agent_system(
            &mut agent,
            "Base NOC\n\nInstruções adicionais do nó:\nChecar BGP",
        );
        assert_eq!(
            agent.instructions,
            "Base NOC\n\nInstruções adicionais do nó:\nChecar BGP"
        );
        merge_agent_system(&mut agent, "Checar BGP");
        assert_eq!(
            agent.instructions,
            "Base NOC\n\nInstruções adicionais do nó:\nChecar BGP"
        );
    }

    #[test]
    fn complete_agent_loop_fails_cleanly_without_provider_config() {
        let dir = temp_root("no-ai");
        let exec = DaemonAiExecutor::new(Paths::with_root(&dir));
        let err = exec
            .complete_agent_loop(None, None, "sys", "hello", 3, "dont_ask")
            .unwrap_err();
        assert!(matches!(err, WorkflowError::Ai(_)), "got {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
