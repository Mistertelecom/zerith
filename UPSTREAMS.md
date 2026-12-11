# Referências

O Zerith é um projeto próprio. Os projetos abaixo foram estudados; a coluna
"O que veio" diz exatamente o que cada um deixou aqui.

| Projeto | Licença | O que veio | Revisão consultada |
| --- | --- | --- | --- |
| OpenHuman | GPL-3.0-only | **Referência de produto e design.** Ideia de harness desktop local; paleta, escala de tipos e geometria da janela reproduzidas como tokens de design. Nenhum crate do OpenHuman é dependência | `5e6d98d433` |
| Tauri 2 | MIT / Apache-2.0 | **Dependência** (`zerith-desktop`), casca desktop nativa para o frontend React/TypeScript sobre o núcleo Rust | `2.x` |
| Claude Code | Proprietária | **Só conceitos** (hooks, camadas de settings, regras `Tool(pattern)`, modo `-p`). Nenhum código copiado | — |
| DeepSeek Harness | MIT | Conceitos de arquitetura reimplementados em Rust. Nenhum código copiado | — |
| Hermes Agent | MIT | Importador read-only do banco `~/.hermes/state.db` (schema lido, não código) | schema verificado na rev `4162ecf1` |
| 9Router | MIT | **Só conceitos** (gateway multi-conta por prioridade, combos, cooldown e failover) e importador opcional de credenciais OAuth. A dependência de runtime externa (`localhost:20128/v1`) foi removida e substituída pelo gateway nativo em Rust | — |
| Agent Skills (spec) | Apache-2.0 | Formato `SKILL.md` adotado | — |
| Aider | Apache-2.0 | **Só ideias**: `linter.py` `basic_lint` (erro de sintaxe pelos nós `ERROR`/ausentes da árvore tree-sitter, no diagnóstico após gravar, `postcheck.rs`) e `repomap.py` `get_ranked_tags` (grafo de quem referencia quem define, pesos e PageRank personalizado do `repo_map`, `builtin/search.rs`). Nenhum código copiado | `main` em 2026-12-02 |
| Hindsight | MIT | **Só conceitos/algoritmos**: busca híbrida multi-braço (trigrama tipo `pg_trgm`, temporal, grafo 1-hop) com fusão RRF no espaço de rank e interleave (`zerith-memory`), contagem de evidência (`proof_count`) e regras de consolidação atômica/anti-lookalike (`zerith-runtime/src/learn.rs`). Nenhum código copiado | `main` em 2026-12-11 |
