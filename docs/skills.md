# Skills

Formato Agent Skills: diretório com `SKILL.md` (frontmatter `name`,
`description`, opcionais `license`, `compatibility`). Ficam em
`<raiz de dados>/skills`.

```bash
zerith skills validate <dir>     # inventário, scripts (não executados), alertas
zerith skills install <dir>
zerith skills enable|disable <nome>
zerith skills update <nome> [dir]   # sem dir, relê a origem gravada na instalação (se for pasta)
zerith skills rollback <nome>
zerith skills merge                # junta as da IA que ensinam a mesma coisa
zerith skills remove <nome>
zerith skills catalog [--refresh]  # repos reais do GitHub; GITHUB_TOKEN opcional
```

- Nada é executado na instalação. Alertas para `curl`, `| sh`, `rm -rf`,
  `Invoke-Expression`.
- No prompt entram só nome + descrição (orçamento `SKILLS_BUDGET_CHARS = 3000`);
  o corpo só quando o usuário nomeia a skill.
- Depois de aprender algo, o Zerith junta sozinho as skills da IA que ensinam o mesmo
  procedimento (`merge.rs`). O modelo escreve o texto; comando ou trecho que faltar é
  devolvido. As antigas ficam guardadas e desligadas, e o nome delas abre a nova;
  remover a junta traz as antigas de volta. Skill da pessoa só é junta se ela ativar.
- Aprende com o resultado: a mensagem seguinte mostra se a resposta anterior funcionou.
  A skill usada ganha ponto; linha errada de skill da IA é corrigida no lugar; a que errou
  em 3 pedidos (e mais do que ajudou) ou nunca foi usada em 45 dias é desligada, não apagada.
- O catálogo grava `fetched_at` e a URL de cada repositório.
