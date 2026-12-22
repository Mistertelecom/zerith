#[cfg(test)]
mod sticky_group_tests {
    use super::super::*;
    use zerith_sessions::SessionSource;
    use zerith_tools::network::DeviceEntry;

    fn device() -> DeviceEntry {
        DeviceEntry {
            name: "core-01".into(),
            client: Some("TelecomSul".into()),
            host: "10.20.0.1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_network_group_comes_from_the_inventory_history_and_stays() {
        let store = Store::open_in_memory().unwrap();
        let sid = store.create_session("t", SessionSource::Native).unwrap().id;
        let devices = [device()];
        let wants = |probe: &str| sticky_groups(&store, &sid, probe, &devices).contains("rede");

        // No keyword of the list, but the inventory names the device/client.
        let probe = "olha o core-01 da telecomsul";
        assert!(!should_include_tool_schema("net_connect", probe));
        assert!(wants(probe));
        assert!(wants("e o 10.20.0.1?"));
        assert!(!wants("corrija os testes do parser"));
        assert!(!inventory_mentioned(
            &[DeviceEntry {
                name: "pe".into(),
                ..Default::default()
            }],
            "pede um café"
        ));

        // A session that used a terminal tool keeps the group (any process).
        store
            .append(
                &sid,
                &NewMessage {
                    tool_name: Some("terminal_send".into()),
                    ..NewMessage::new(Role::Tool, "ok")
                },
            )
            .unwrap();
        assert!(wants("agora corrija os testes do parser"));

        // Once offered in a session, a group stays (browser here).
        let other = store.create_session("u", SessionSource::Native).unwrap().id;
        let groups = |p: &str| sticky_groups(&store, &other, p, &[]);
        assert!(!groups("resuma o readme").contains("browser"));
        remember_groups(&other, &["browser_open".into(), "read_file".into()]);
        let g = groups("resuma o readme");
        assert!(g.contains("browser") && !g.contains("rede"), "{g:?}");
        assert_eq!(tool_group("workflow_run"), Some("workflows"));
        assert_eq!(tool_group("lsp"), Some("lsp"));
        assert_eq!(tool_group("lsp_hover"), Some("lsp"));
        assert_eq!(tool_group("generate_image"), Some("midia"));
        assert_eq!(tool_group("generate_video"), Some("midia"));
        assert_eq!(tool_group("shell"), None);

        // A loaded skill brings the gated tools it names, by exact name only.
        let reg = Registry::new();
        let specs = reg.specs();
        let body = "Rode `browser{action: \"eval\"}` e cheque o `console`; nada de browser_like.";
        let added: Vec<String> = skill_tool_defs(&specs, &[], body)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(added, ["browser"], "{added:?}");
        let have = [ToolDef {
            name: "browser".into(),
            description: String::new(),
            parameters: json!({}),
        }];
        assert!(skill_tool_defs(&specs, &have, body).is_empty());
        assert!(skill_tool_defs(&specs, &[], "use o shell e read_file").is_empty());

        // Once media tools are offered in a session, "midia" stays sticky.
        let media_sid = store.create_session("m", SessionSource::Native).unwrap().id;
        assert!(!sticky_groups(&store, &media_sid, "corrija o bug", &[]).contains("midia"));
        remember_groups(&media_sid, &["generate_image".into()]);
        assert!(sticky_groups(&store, &media_sid, "corrija o bug", &[]).contains("midia"));
    }
}

#[cfg(test)]
mod shrink_tests {
    use super::super::shrink_at;

    #[test]
    fn with_billion_context_zerith_only_shrinks_near_the_edge() {
        // 1M window, 20k of tool schemas, the usual 80% budget.
        let budget = 1_000_000 * 8 / 10 - 20_000;
        assert_eq!(shrink_at(1_000_000, 20_000, budget, false), budget);
        assert_eq!(shrink_at(1_000_000, 20_000, budget, true), 930_000);
        // Never below the normal budget, even when the schemas eat the window.
        assert_eq!(shrink_at(100_000, 90_000, 25_000, true), 25_000);
    }
}

#[cfg(test)]
mod approval_grant_tests {
    use super::super::*;

    #[test]
    fn a_leading_sleep_is_split_from_what_follows_it() {
        assert_eq!(
            leading_sleep("sleep 60; tail x.log"),
            Some((60, "tail x.log"))
        );
        assert_eq!(leading_sleep(" sleep 5s && ls\n"), Some((5, "ls")));
        assert_eq!(leading_sleep("sleep 9\ncat a; ls"), Some((9, "cat a; ls")));
        assert_eq!(leading_sleep("sleep 30"), Some((30, "")));
        for other in [
            "sleep 1.5; ls",
            "sleep 5 || ls",
            "sleep 5 & ls",
            "sleep 2>x",
            "sleep $N; ls",
            "ls; sleep 5",
        ] {
            assert_eq!(leading_sleep(other), None, "{other}");
        }
    }

    /// A message wakes `sleep` early and is not lost: the next drain still
    /// returns it, in order.
    #[test]
    fn sleep_wakes_on_a_message_and_keeps_it() {
        let (tx, rx) = inbox_channel();
        let agent = AgentOptions {
            inbox: Some(&rx),
            ..AgentOptions::default()
        };
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            tx.send("pare e veja o log");
            tx
        });
        let started = Instant::now();
        let text = sleep_until_woken(30, "s", &agent, &Cancel::default());
        assert!(started.elapsed() < Duration::from_secs(5), "woke early");
        assert!(text.contains("mensagem do usuário"), "{text}");
        let _tx = sender.join().unwrap();
        assert_eq!(rx.drain(false), vec!["pare e veja o log".to_string()]);
        // Time runs out when nothing happens; a stop ends it at once.
        let quiet = AgentOptions::default();
        assert!(sleep_until_woken(1, "s", &quiet, &Cancel::default()).contains("tempo cumprido"));
        let c = Cancel::default();
        c.cancel();
        assert!(sleep_until_woken(30, "s", &quiet, &c).contains("cancelado"));
    }

    struct NoServices;

    impl zerith_tools::Services for NoServices {
        fn agent(
            &self,
            _: &str,
            _: zerith_tools::AgentRequest,
            _: &zerith_providers::Cancel,
            _: Instant,
            _: zerith_tools::EventSink,
        ) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn agent_result(
            &self,
            _: &str,
            _: &str,
            _: &zerith_providers::Cancel,
            _: Instant,
        ) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn tasks(
            &self,
            _: &str,
            _: &str,
            _: &serde_json::Value,
        ) -> std::result::Result<String, String> {
            Err("unused".into())
        }
        fn skill(&self, _: &str) -> std::result::Result<zerith_tools::SkillLoad, String> {
            Err("unused".into())
        }
    }

    /// The wait on a job ends with the job, or when it goes silent for too
    /// long: a server left running never holds the turn for good.
    #[test]
    fn a_wait_on_a_job_ends_with_it_or_with_its_silence() {
        if zerith_core::shellparse::Dialect::NATIVE() != zerith_core::shellparse::Dialect::Sh {
            return;
        }
        let ws = tempfile::tempdir().unwrap();
        let policy = Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            ws.path(),
        );
        let sid = format!("wait-job-{}", std::process::id());
        let reg = zerith_tools::Registry::new();
        reg.host().bind(&sid, Arc::new(NoServices));
        let ctx = zerith_tools::CallCtx {
            workspace: ws.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let agent = AgentOptions {
            tools: Some(&reg),
            ..AgentOptions::default()
        };
        let run = |cmd: &str| {
            reg.call(
                "shell",
                &json!({"command": cmd, "run_in_background": true}),
                &ctx,
            )
            .unwrap()
        };
        run("sleep 9");
        let t = Instant::now();
        let (moved, why) = wait_on_job(1, Duration::from_secs(2), &sid, &agent, &Cancel::default());
        assert!(!moved && why.contains("sem saída nova"), "{why}");
        assert!(t.elapsed() < Duration::from_secs(6), "{why}");
        let (moved, why) =
            wait_on_job(1, Duration::from_secs(60), &sid, &agent, &Cancel::default());
        assert!(moved && why.contains("terminou"), "{why}");
        assert!(t.elapsed() < Duration::from_secs(25), "{why}");
    }

    /// Only the exact line `view_image` writes becomes an attaching message.
    #[test]
    fn only_the_view_image_line_becomes_an_image_message() {
        let m = zerith_tools::IMAGE_MARKER;
        assert_eq!(
            image_message(&format!("{m} png, 3 KB: ![imagem](<C:/x/a.png>)")),
            Some(format!("{m} ![imagem](<C:/x/a.png>)"))
        );
        assert_eq!(image_message("![imagem](<C:/x/a.png>)"), None, "no marker");
        assert_eq!(
            image_message(&format!("{m} png, 3 KB: ![imagem](<a.png>)\n![b](<c.png>)")),
            None,
            "one line only"
        );
        assert_eq!(image_message(&format!("{m} x: ![imagem](<a<b.png>)")), None);
    }

    /// The last two tool screenshots stay images; older ones become a line,
    /// and an image the user attached is never touched.
    #[test]
    fn only_the_latest_tool_screenshots_stay_attached() {
        let m = zerith_tools::IMAGE_MARKER;
        let shot = |n: u8| ChatMessage::user(format!("{m} ![imagem](<C:/s/{n}.png>)"));
        let mut msgs = vec![
            ChatMessage::user("veja ![print](<C:/u/meu.png>)"),
            shot(1),
            shot(2),
            ChatMessage::synthetic_user("ok"),
            shot(3),
        ];
        retire_old_tool_images(&mut msgs, 2);
        assert_eq!(msgs[0].content, "veja ![print](<C:/u/meu.png>)");
        assert_eq!(
            msgs[1].content,
            "[older screenshot, no longer attached: C:/s/1.png]"
        );
        assert!(msgs[1].synthetic);
        assert!(msgs[2].content.starts_with(m) && !msgs[2].synthetic);
        assert!(msgs[4].content.starts_with(m));
    }

    /// `monitor` runs a shell command: the grant the user gave `shell` for
    /// `git status *` covers it, and one given to the monitor covers shell.
    #[test]
    fn a_monitor_shares_the_shell_grant() {
        assert_eq!(
            approval_grant_key("monitor", &json!({"command": "git status -s"})),
            approval_grant_key("shell", &json!({"command": "git status -s"}))
        );
        assert_ne!(
            approval_grant_key("monitor", &json!({"command": "git status && rm -rf /"})),
            approval_grant_key("monitor", &json!({"command": "git status"}))
        );
    }

    #[test]
    fn shell_prefix_scopes_simple_commands_and_isolates_chained_ones() {
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "git status -s"})),
            "shell:prefix:git status *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "cargo test --lib"})),
            "shell:prefix:cargo test *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "ping -c 4 8.8.8.8"})),
            "shell:prefix:ping *"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "git status && rm -rf /"})),
            "shell:exact:git status && rm -rf /"
        );
        assert_eq!(
            approval_grant_key("shell", &json!({"command": "ls | xargs rm"})),
            "shell:exact:ls | xargs rm"
        );
        // An interpreter is granted per script or module, never as a whole:
        // `python manage.py test` covers `python manage.py migrate`, while
        // inline code stays exact.
        for (cmd, key) in [
            ("python manage.py test", "shell:prefix:python manage.py *"),
            ("node x.js --port 3", "shell:prefix:node x.js *"),
            ("python -m pytest -q", "shell:prefix:python -m pytest *"),
        ] {
            assert_eq!(
                approval_grant_key("shell", &json!({ "command": cmd })),
                key,
                "{cmd}"
            );
        }
        for cmd in [
            "python -c print(1)",
            "powershell -Command Get-Process",
            "powershell -enc ZQBjAGgAbwA=",
            "cmd /c dir",
            "node -e 1",
        ] {
            assert_eq!(
                approval_grant_key("shell", &json!({ "command": cmd })),
                format!("shell:exact:{cmd}"),
                "{cmd}"
            );
        }
        assert_eq!(
            approval_grant_key("write_file", &json!({"path": "a.txt"})),
            "write_file"
        );
        assert_eq!(
            approval_grant_key("web_fetch", &json!({"url": "https://example.com"})),
            "web_fetch"
        );
        assert_eq!(
            approval_grant_key(
                "web_fetch",
                &json!({"url": "http://127.0.0.1", "allow_private": true})
            ),
            "web_fetch:private"
        );
    }

    #[test]
    fn shared_grants_persist_across_approval_channels() {
        let shared: SharedGrants = Arc::default();
        let (_tx1, gate1) = approval_channel_with_grants(shared.clone());
        gate1.grant("shell:prefix:git commit *");
        let (_tx2, gate2) = approval_channel_with_grants(shared);
        assert!(gate2.granted("shell:prefix:git commit *"));
        assert!(!gate2.granted("shell:exact:git commit -m x && rm -rf ."));
    }

    /// In the network benchmark the orchestrator spent ~30k output tokens
    /// writing the diagnosis and the plan into its `agent` prompts (12k chars)
    /// and the executor only copied them. It must hand over the goal.
    #[test]
    fn the_orchestrator_hands_over_the_goal_not_the_finished_content() {
        let b = orchestrator_block("claude-sonnet-5-5", "claude-sonnet-5-5");
        assert!(b.contains("Delegue o objetivo, não o conteúdo"), "{b}");
        assert!(b.contains("NÃO escreva no prompt o código"), "{b}");
        assert!(b.contains("como saber que terminou"), "{b}");
    }

    #[test]
    fn the_orchestrator_contract_requires_review_and_verification() {
        let b = orchestrator_block("claude-sonnet-5-5", "claude-haiku");
        for needle in [
            "Fluxo obrigatório",
            "task_plan",
            "auto-relato",
            "critério de aceite",
            "comando de verificação",
            "agent_manage",
            "áreas **disjuntas**",
            "duas vezes",
            "resultado parcial: limite de passos",
            "Verificação",
            "arquivos tocados",
        ] {
            assert!(b.contains(needle), "missing {needle:?} in {b}");
        }
    }

    #[test]
    fn orchestrator_root_keeps_brain_tools_and_delegates_execution_tools() {
        for allowed in [
            "agent",
            "agent_manage",
            "read_file",
            "list_dir",
            "glob",
            "grep",
            "repo_map",
            "lsp",
            "diagnostics",
            "view_image",
            "web_search",
            "web_fetch",
            "task_plan",
            "task_create",
            "skill",
            "memory",
            "net_inventory",
            "net_audit",
            "net_zabbix",
            "net_grafana",
            "generate_image",
            "generate_video",
            // Targeted edits for a review's small findings.
            "edit_file",
            "multi_edit",
            "apply_patch",
        ] {
            assert!(
                is_orchestrator_root_tool(allowed),
                "expected root tool: {allowed}"
            );
        }
        for excluded in [
            "shell",
            "write_file",
            "replace_files",
            "net_connect",
            "terminal_batch",
            // Dead legacy aliases removed from root whitelist:
            "agent_result",
            "agent_list",
            "agent_send",
            "agent_stop",
            "memory_save",
            "memory_recall",
            "memory_update",
            "memory_forget",
            "memory_search",
            "memory_delete",
        ] {
            assert!(
                !is_orchestrator_root_tool(excluded),
                "unexpected root tool: {excluded}"
            );
        }
    }

    #[test]
    fn contextual_schema_pruning_drops_unrelated_niche_tools_and_keeps_relevant_ones() {
        let netops_ctx = "conecte por ssh na mikrotik do cliente acme e veja o bgp";
        assert!(should_include_tool_schema("net_connect", netops_ctx));
        assert!(should_include_tool_schema("terminal_batch", netops_ctx));
        assert!(should_include_tool_schema("shell", netops_ctx));
        assert!(!should_include_tool_schema("browser_click", netops_ctx));
        assert!(!should_include_tool_schema("lsp_hover", netops_ctx));
        assert!(!should_include_tool_schema("image_generate", netops_ctx));
        assert!(!should_include_tool_schema("generate_image", netops_ctx));
        assert!(!should_include_tool_schema("generate_video", netops_ctx));
        assert!(!should_include_tool_schema("create_skill", netops_ctx));

        // Real tool names: `browser` and `generate_image`/`generate_video` are
        // pruned on pure coding/networking turns to save schema tokens.
        let code_ctx = "os testes estão falhando, corrija o código em netcalc/";
        for t in [
            "net_connect",
            "net_inventory",
            "terminal_send",
            "browser",
            "generate_image",
            "generate_video",
        ] {
            assert!(!should_include_tool_schema(t, code_ctx), "{t}");
        }
        // Generic programming prompts mentioning server/backup/client must not inject ~3.5k tokens of net_* schemas.
        for generic in [
            "o servidor http falhou no endpoint /health",
            "faca backup do sqlite antes da migracao",
            "o cliente http retornou 502",
        ] {
            assert!(
                !should_include_tool_schema("net_connect", generic),
                "{generic}"
            );
        }
        assert!(should_include_tool_schema("read_file", code_ctx));
        assert!(should_include_tool_schema(
            "net_inventory",
            "cadastre o roteador do cliente acme"
        ));
        assert!(should_include_tool_schema(
            "browser",
            "abra o painel do grafana"
        ));
        // Media tools unlock immediately on media-intent prompts and stay sticky
        // via `tool_group(...) == Some("midia")`.
        for p in [
            "gere a imagem de um gato segurando uma espaço nave",
            "crie um vídeo curto do pôr do sol",
            "faça um vídeo curto do pôr do sol",
            "crie uma imagem de um gato",
            "desenhe um logo para o projeto",
        ] {
            assert!(should_include_tool_schema("generate_image", p), "{p}");
            assert!(should_include_tool_schema("generate_video", p), "{p}");
        }
        assert_eq!(tool_group("generate_image"), Some("midia"));
        assert_eq!(tool_group("generate_video"), Some("midia"));
        assert!(is_orchestrator_root_tool("generate_image"));

        let browser_ctx = "abra o navegador em https://10.0.0.1 e tire um screenshot";
        assert!(should_include_tool_schema("browser_open", browser_ctx));
        assert!(should_include_tool_schema(
            "browser_screenshot",
            browser_ctx
        ));
    }

    #[test]
    fn desktop_inspect_unlocks_for_modern_desktop_stacks_only() {
        for prompt in [
            "compile o app tauri e confira se abriu",
            "o cliente electron travou ao abrir",
            "ajuste o layout qt da janela principal",
            "verifique o dialogo gtk na inicializacao",
            "teste o app flutter no windows",
            "avalonia nao renderizou a lista",
            "teste o instalador nsis gerado",
            "o icone na tray nao aparece",
            "o app minimizou para a bandeja",
        ] {
            assert!(
                should_include_tool_schema("desktop_inspect", prompt),
                "{prompt}"
            );
        }
        for generic in [
            "corrija o parser sql em src/db.rs",
            "verifique bgp no roteador core-01",
        ] {
            assert!(
                !should_include_tool_schema("desktop_inspect", generic),
                "{generic}"
            );
        }
    }

    #[test]
    fn bot_and_workflow_test_node_gating_unlock_on_natural_prompts() {
        for prompt in [
            "crie um bot especialista em mikrotik",
            "quero criar bot para atendimento noc",
            "edite ou crie um novo bot de monitoramento",
        ] {
            assert!(
                should_include_tool_schema("create_agent", prompt),
                "expected create_agent unlocked for: {prompt}"
            );
        }
        assert!(!should_include_tool_schema(
            "create_agent",
            "liste os arquivos da pasta src"
        ));
        assert!(should_include_tool_schema(
            "workflow_test_node",
            "teste apenas um no do workflow de monitoramento"
        ));
    }
}

#[cfg(test)]
mod runtime_hardening_tests {
    use super::super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zerith_providers::{Protocol, ProviderConfig, ProviderKind, RetryPolicy};
    use zerith_security::{preset, Mode};
    use zerith_sessions::SessionSource;
    use zerith_tools::{CallCtx, Exec, Permission, Tool, ToolSpec};

    fn serve_raw(responses: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for resp in responses {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                log.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        (url, seen)
    }

    fn anthropic_sse(events: &[(&str, Value)]) -> String {
        let mut s = String::from(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        for (ev, data) in events {
            s.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
        }
        s
    }

    #[test]
    fn apply_stream_event_captures_thinking_blocks_and_replays_in_multi_step_turn() {
        let mut step_out = StepOut::default();
        let mut painted = false;
        let blocks = vec![json!({
            "type": "thinking",
            "thinking": "passo interno",
            "signature": "sig-abc"
        })];
        apply_stream_event(
            StreamEvent::ThinkingBlocks(blocks.clone()),
            &mut step_out,
            &mut painted,
            &mut |_| {},
        );
        assert_eq!(step_out.thinking_blocks, blocks);

        let step1 = anthropic_sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10, "output_tokens": 1}}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "analisando"}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-123"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "list_dir", "input": {}}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\".\"}"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 1}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 5}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ]);
        let step2 = anthropic_sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 20, "output_tokens": 1}}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "concluido"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 3}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ]);

        let (url, seen) = serve_raw(vec![step1, step2]);
        let mut cfg = ProviderConfig::new(ProviderKind::Anthropic).with_key("k");
        cfg.base_url = url;
        cfg.protocol = Protocol::Anthropic;
        cfg.timeout_ms = 5_000;
        let client = Client::new(cfg).unwrap().with_retry(RetryPolicy {
            max_retries: 0,
            base_ms: 1,
            max_ms: 5,
            max_retry_after_ms: 1_000,
        });
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("thinking", SessionSource::Native)
            .unwrap()
            .id;
        let reg = Registry::new();
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
        let report = run_agent_turn(
            &store,
            &client,
            TurnContext {
                no_project_instructions: true,
                ..Default::default()
            },
            AgentOptions {
                tools: Some(&reg),
                policy: Some(&policy),
                ..Default::default()
            },
            &sid,
            "claude-sonnet-4",
            "liste",
            &Cancel::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(report.text, "concluido");

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let step2_msgs = reqs[1]["messages"].as_array().unwrap();
        let assistant_msg = step2_msgs
            .iter()
            .find(|m| m["role"] == "assistant")
            .expect("step 2 must replay assistant message");
        let content = assistant_msg["content"].as_array().unwrap();
        assert!(
            content.iter().any(|b| b["type"] == "thinking"
                && b["thinking"] == "analisando"
                && b["signature"] == "sig-123"),
            "step 2 assistant message must preserve signed thinking block: {content:?}"
        );
    }

    #[test]
    fn cancelling_during_tool_group_skips_unstarted_calls_and_hooks() {
        struct CountingTool {
            spec: ToolSpec,
            cancel_on_run: Cancel,
            runs: Arc<AtomicUsize>,
        }
        impl Tool for CountingTool {
            fn spec(&self) -> &ToolSpec {
                &self.spec
            }
            fn action(
                &self,
                _args: &Value,
                _ctx: &CallCtx<'_>,
            ) -> zerith_tools::Result<Option<zerith_security::Action>> {
                Ok(None)
            }
            fn run(
                &self,
                _args: &Value,
                _ctx: &CallCtx<'_>,
                _exec: &Exec<'_>,
            ) -> zerith_tools::Result<String> {
                self.runs.fetch_add(1, Ordering::SeqCst);
                self.cancel_on_run.cancel();
                Ok("ran-first".into())
            }
            fn concurrency_safe(&self, _args: &Value) -> bool {
                true
            }
        }
        struct CountMiddleware {
            before_calls: Arc<AtomicUsize>,
            after_calls: Arc<AtomicUsize>,
            cancel_on_second_before: Option<Cancel>,
        }
        impl Middleware for CountMiddleware {
            fn before(&self, _call: &mut crate::ToolInvocation) -> crate::Flow {
                let n = self.before_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    if let Some(c) = &self.cancel_on_second_before {
                        c.cancel();
                    }
                }
                crate::Flow::Continue
            }
            fn after(&self, _call: &crate::ToolInvocation, _result: &mut crate::ToolOutcome) {
                self.after_calls.fetch_add(1, Ordering::SeqCst);
            }
        }

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             data: {}\n\n\
             data: [DONE]\n\n",
            json!({"choices":[{"delta":{"tool_calls":[
                {"index": 0, "id": "c1", "function": {"name": "t_safe", "arguments": "{}"}},
                {"index": 1, "id": "c2", "function": {"name": "t_safe", "arguments": "{}"}},
                {"index": 2, "id": "c3", "function": {"name": "t_safe", "arguments": "{}"}}
            ]}}]})
        );
        let (base, _) = serve_raw(vec![resp]);
        let mut cfg = ProviderConfig::new(ProviderKind::Custom).with_key("k");
        cfg.base_url = format!("{base}/v1");
        cfg.protocol = zerith_providers::Protocol::OpenAi;
        cfg.timeout_ms = 5_000;
        let client = Client::new(cfg).unwrap().with_retry(RetryPolicy {
            max_retries: 0,
            base_ms: 1,
            max_ms: 5,
            max_retry_after_ms: 1_000,
        });

        let cancel = Cancel::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let before_calls = Arc::new(AtomicUsize::new(0));
        let after_calls = Arc::new(AtomicUsize::new(0));
        let mut reg = Registry::empty();
        reg.register(Box::new(CountingTool {
            spec: ToolSpec {
                name: "t_safe".into(),
                description: "safe".into(),
                parameters: json!({"type": "object"}),
                returns: "text",
                permission: Permission::Read,
                timeout: Duration::from_secs(5),
                cancellable: true,
                local: true,
                source: "test".into(),
            },
            cancel_on_run: cancel.clone(),
            runs: Arc::clone(&runs),
        }));
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("cancel-group", SessionSource::Native)
            .unwrap()
            .id;

        let err = run_agent_turn(
            &store,
            &client,
            TurnContext {
                no_project_instructions: true,
                ..Default::default()
            },
            AgentOptions {
                tools: Some(&reg),
                policy: Some(&policy),
                middleware: vec![Box::new(CountMiddleware {
                    before_calls: Arc::clone(&before_calls),
                    after_calls: Arc::clone(&after_calls),
                    cancel_on_second_before: Some(cancel.clone()),
                })],
                max_parallel_tools: 1,
                ..Default::default()
            },
            &sid,
            "m",
            "oi",
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, RunError::Provider(ProviderError::Cancelled)));
        assert_eq!(
            before_calls.load(Ordering::SeqCst),
            1,
            "c2 and c3 must not run PreToolUse"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            0,
            "c1 must not execute after cancel"
        );
        assert_eq!(
            after_calls.load(Ordering::SeqCst),
            0,
            "unstarted calls must not run PostToolUseFailure"
        );

        let msgs = store.messages(&sid, 20, 0).unwrap();
        let tool_msgs: Vec<_> = msgs.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(tool_msgs.len(), 3, "every tool call stays paired");
        assert!(tool_msgs.iter().all(|m| m.content == "[cancelado]"));
    }

    #[test]
    fn deleted_helper_files_are_pruned_before_verify_nudge() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let keep = ws.path().join("app.py");
        let gone = ws.path().join("_front.ps1");
        std::fs::write(&keep, "print('ok')\n").unwrap();
        std::fs::write(&gone, "echo 1\n").unwrap();
        let mut unverified = vec!["_front.ps1".to_string(), "app.py".to_string()];
        std::fs::remove_file(&gone).unwrap();
        retain_existing_unverified(ws.path(), &mut unverified);
        assert_eq!(unverified, vec!["app.py".to_string()]);
    }
}

#[cfg(test)]
mod ends_turn_tests {
    use super::super::*;

    #[test]
    fn an_answer_that_asks_the_person_ends_the_turn() {
        // The three endings seen in sessions that went on working anyway.
        assert!(asks_the_person(
            "Antes de executar, mostro os comandos e espero sua aprovação; a coleta só ligo com outro OK seu."
        ));
        assert!(asks_the_person(
            "Quer que eu abra o `.exe` para você apontar na Globenet, ou prefere a prévia (sem aplicar)?"
        ));
        assert!(asks_the_person("Aplico a linha acima? **"));
        assert!(asks_the_person("Should I apply it? Let me know."));
        // A report that only states what was done does not.
        assert!(!asks_the_person(
            "Testes passaram (60 OK). O instalador está em dist/ e o serviço subiu."
        ));
        assert!(!asks_the_person(
            "Implementação coerente. Aguardo os testes do agente."
        ));
        // A question early in a long answer is not its ending.
        let long = format!(
            "Por que caiu? Porque o MTU estava errado. {}",
            "Corrigido e conferido. ".repeat(20)
        );
        assert!(!asks_the_person(&long));
    }

    #[test]
    fn edits_left_unchecked_by_a_question_are_named_to_the_person() {
        let one = unverified_notice(&[r"D:\app\server\main.go".to_string()]);
        assert!(one.starts_with("1 arquivo editado sem teste"), "{one}");
        assert!(one.contains("`main.go`"), "{one}");
        let many: Vec<String> = (1..=6).map(|i| format!("src/m{i}.rs")).collect();
        let text = unverified_notice(&many);
        assert!(text.starts_with("6 arquivos editados"), "{text}");
        assert!(
            text.contains("`m4.rs`") && !text.contains("m5.rs"),
            "{text}"
        );
        assert!(text.contains("e mais 2"), "{text}");
    }

    #[test]
    fn only_a_document_read_can_suggest_a_skill() {
        assert!(is_task_document("TASK.md"));
        assert!(is_task_document(r"D:\proj\docs\SPEC.txt"));
        assert!(is_task_document("README"));
        assert!(!is_task_document("server/internal/store/sqlite.go"));
        assert!(!is_task_document("src/App.tsx"));
        assert!(!is_task_document("data.json"));
    }
}

#[cfg(test)]
mod job_verification_tests {
    use super::super::*;

    /// A test run in a background job counts as verification when the job
    /// ends with exit 0; a failed or cut command does not.
    #[test]
    fn a_finished_background_test_run_verifies_the_edits() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let mut unverified = vec!["src/lib.rs".to_string()];

        let failed = "<system-reminder>\n[Job job-2: cargo test 2>&1] terminou (exit 101). Últimas linhas:\nerror";
        credit_finished_jobs(failed, dir.path(), &mut unverified);
        assert_eq!(unverified, ["src/lib.rs"]);

        let cut = "[Job job-3: cargo test --workspace --all-features --no-fail-fast -- --test-threads 1 --nocaptu…] terminou (exit 0).";
        credit_finished_jobs(cut, dir.path(), &mut unverified);
        assert_eq!(unverified, ["src/lib.rs"]);

        let ok = "Notas:\n\n[Job job-4: cargo test 2>&1] terminou (exit 0). Últimas linhas:\ntest result: ok";
        credit_finished_jobs(ok, dir.path(), &mut unverified);
        assert!(unverified.is_empty(), "{unverified:?}");
    }
}

#[cfg(test)]
mod auto_effort_tests {
    use super::super::*;

    #[test]
    fn auto_raises_a_heavy_task_to_the_level_set_for_the_model() {
        // Heavy task: the configured level when higher, as Claude Code's
        // per-model setting gives it.
        assert_eq!(auto_effort("high", Some("xhigh")), "xhigh");
        assert_eq!(auto_effort("high", Some("max")), "max");
        // A lower configured level never pulls a heavy task down.
        assert_eq!(auto_effort("high", Some("medium")), "high");
        // Light tasks keep what the picker chose: no xhigh for "oi".
        assert_eq!(auto_effort("low", Some("xhigh")), "low");
        assert_eq!(auto_effort("medium", Some("xhigh")), "medium");
        assert_eq!(auto_effort("high", None), "high");
    }
}

#[cfg(test)]
mod turn_effort_tests {
    use super::super::*;

    /// What the chat's effort picker sends is what the provider gets.
    #[test]
    fn the_chosen_level_is_sent_and_off_sends_none() {
        let f = |l: &str| TurnEffort::Fixed(Some(l.to_string()));
        assert_eq!(turn_effort(Some("xhigh"), None, true), f("xhigh"));
        assert_eq!(
            turn_effort(Some("XHigh"), Some("medium"), true),
            f("xhigh"),
            "a choice beats the setting"
        );
        assert_eq!(turn_effort(Some("max"), None, false), f("max"));
        // Off is no reasoning, not "nothing chosen" (which is high on Claude):
        // the chat used to send null for Off and got high.
        assert_eq!(
            turn_effort(Some("off"), Some("xhigh"), true),
            TurnEffort::Fixed(None)
        );
        assert_eq!(turn_effort(Some("auto"), None, true), TurnEffort::Auto);
        // Nothing chosen: the setting, else high on Claude, none elsewhere.
        assert_eq!(turn_effort(None, Some("xhigh"), true), f("xhigh"));
        assert_eq!(turn_effort(None, None, true), f("high"));
        assert_eq!(
            turn_effort(Some("  "), None, false),
            TurnEffort::Fixed(None)
        );
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::super::*;

    #[test]
    fn a_screen_edit_is_unseen_until_a_capture_after_it() {
        let mut unseen = Vec::new();
        let edit = |p: &str| serde_json::json!({"path": p});
        track_visual("edit_file", &edit("src/App.tsx"), &mut unseen);
        track_visual("write_file", &edit("src/lib/util.ts"), &mut unseen);
        track_visual("write_file", &edit("src/App.test.tsx"), &mut unseen);
        assert_eq!(unseen, ["src/App.tsx"]);
        track_visual(
            "browser",
            &serde_json::json!({"action": "batch", "steps": [{"action": "screenshot"}]}),
            &mut unseen,
        );
        assert!(unseen.is_empty());
        // Edited again after the capture: unseen again.
        track_visual(
            "apply_patch",
            &serde_json::json!({"patch": "*** Update File: web/style.css\n+a{}"}),
            &mut unseen,
        );
        assert_eq!(unseen, ["web/style.css"]);
        track_visual(
            "browser",
            &serde_json::json!({"action": "snapshot"}),
            &mut unseen,
        );
        assert_eq!(unseen.len(), 1, "text is not a look");
        assert!(look_nudge(&unseen).contains("web/style.css"));
    }

    #[test]
    fn only_a_long_turn_is_told_to_deliver() {
        let s = std::time::Duration::from_secs;
        assert!(delivery_note(5, s(60)).is_none());
        assert!(delivery_note(DELIVER_STEPS, s(60)).is_some());
        assert!(delivery_note(3, s(601)).is_some());
    }
}
