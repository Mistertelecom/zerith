# Memória

Fatos no mesmo arquivo SQLite das sessões (`zerith-memory`, FTS5 + bm25).

- **Escopo:** `user:<ZERITH_USER>` ou `user:local` (`zerith_memory::default_scope`),
  igual no CLI e na janela; numa pasta de projeto, os fatos do trabalho vão para
  `project:<pasta>`, e a conversa lê os dois.
- **Tipo:** `fact`, `preference`, `decision`, `instruction`, `entity`, `project`.
- **Confiança:** `confirmed` (o usuário disse) ou `inferred`; nunca exibidos
  como a mesma coisa.

## Captura

- Pedido explícito: `lembre que …`, `lembre-se que …`, `remember that …`.
- A ferramenta `memory` (o modelo salva por conta própria, como `inferred`).
  Quando já há fato sobre o mesmo assunto, ela mostra os parecidos e pede
  `replaces=<id>` (o novo substitui o antigo, que sai e fica no histórico) ou
  `replaces=0` (outro assunto): um projeto que mudou de `F:` para `D:` não
  fica mais com os dois caminhos.
- A revisão depois do turno (`learn`), que vê as regras e os fatos ligados ao
  que o turno tocou e atualiza um fato em vez de repetir.
- Uma limitação do próprio Zerith (suas ferramentas, o harness) não vira
  memória: é corrigida nas atualizações e o contorno salvo passaria a enganar.
  As já salvas são arquivadas na troca de versão.

## Recall

Uma vez por turno, até 2000 caracteres (`[memory] budget_chars`), inserido no
lembrete do turno, nesta ordem:

1. **Instruções**, todas, as confirmadas primeiro, em todo turno.
2. **O que a busca achou** e casa com o pedido: dois termos do assunto, metade
   deles num pedido curto, ou o melhor acerto. Palavras de pedido ("corrija",
   "teste", "falha") não contam. Decisões, entidades, fatos e projetos entram
   só assim.
3. **Preferências confirmadas no Zerith** (o perfil), no espaço que sobrar.
   Linhas importadas de outro agente entram pela busca.

Falha de recall não derruba o turno. `[memory] paused = true` em
`settings.toml` desliga a memória em `zerith -p`.

## Curadoria

`zerith memory curate` (ou **Memória › Revisar memória** na janela) monta um
plano e só aplica com confirmação:

- **fundir** quase cópias (palavras em comum) e, pelo modelo de aprendizado,
  fatos do mesmo assunto que se repetem ou se contradizem com outras palavras:
  o que fica recebe um texto único com o que ainda vale. Num grupo que junta o
  escopo do usuário com o de um projeto, fica o fato do usuário;
- **arquivar** o que não chega a um prompt há 30 dias.

Fundir e arquivar são reversíveis; nada é apagado. O daemon avisa a cada
`[memory] curate_every_days` dias quando há algo a revisar.

Uma vez por banco, as linhas de perfil importadas do Hermes que tinham virado
"preferência" ganham o tipo certo: regra → instrução, como quer ser atendido →
preferência, o resto (projetos, equipamentos, hobbies) → fato. O que mudou
fica registrado em `memory.profile_reclassified`.

## Administrar

```bash
zerith memory list user:local
zerith memory recall user:local "editor"
zerith memory edit <id> "novo texto"
zerith memory forget <id>          # tombstone: não ressuscita
zerith memory curate [--yes]       # plano de fusões e arquivamentos
zerith memory unarchive <id>
zerith memory export [user:local]  # JSONL; sem escopo, todos
zerith memory import fatos.jsonl   # ids novos; fato repetido não duplica
zerith memory pause|resume|status  # extração automática (gravado no banco)
```

`pause` para só a **extração automática**; `memory remember` e a recuperação
continuam. `[memory] paused = true` em `settings.toml` é outra chave: desliga a
memória inteira em `zerith -p`.

A janela tem o painel **Memória**.
