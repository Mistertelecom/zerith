# Avisos de terceiros

O Zerith é distribuído sob **GPL-3.0-only** (texto em [LICENSE](LICENSE)).

## Dependências

Crates Rust (incluindo Tauri 2 em `zerith-desktop`), com versão e licença:
[DEPENDENCY_LICENSES.md](DEPENDENCY_LICENSES.md) (gerado; regenere com
`python scripts/dependency-licenses.py`).

Licenças com obrigação além de "manter o aviso":

- **CDLA-Permissive-2.0** (`webpki-roots`): manter o texto da licença ao
  redistribuir os dados.
- **Unicode-3.0**, **BSL-1.0**, **ISC**, **Zlib**, **BSD-***: manter aviso.

## Formatos e APIs usados sem código

Agent Skills (Apache-2.0, formato), Hermes Agent (MIT, schema), 9Router
(MIT, API HTTP). OpenHuman (GPL-3.0-only): referência de design, tokens
reproduzidos sem copiar arquivos. Claude Code e DeepSeek Harness: só
conceitos, ver
[UPSTREAMS.md](UPSTREAMS.md).

## billion-context (programa externo, não embutido)

Conversas longas usam o [billion-context](https://github.com/ranxianglei/billion-context)
(MIT + termo de atribuição), instalado à parte com `npm install -g billion-context` e executado
como processo local. O Zerith não copia nem distribui o código dele; o crédito aparece em
Ajustes › Geral › Conversas longas, como a licença pede.

## ntc-templates (embutido no binário)

`crates/zerith-tools/ntc-templates/` traz, sem alteração, os templates TextFSM
de cisco_ios, cisco_nxos, cisco_xr, mikrotik_routeros, huawei_vrp,
huawei_smartax, huawei_ont e zte_zxros do
[ntc-templates](https://github.com/networktocode/ntc-templates) v9.4.1
(commit `d0f5c62`, Apache-2.0, © 2015 Jason Edelman, Network to Code, LLC) e
o arquivo `index` deles filtrado para essas plataformas. O aviso de licença
original está em `crates/zerith-tools/ntc-templates/LICENSE`; o projeto não
tem arquivo NOTICE. As fixtures de `crates/zerith-tools/tests/fixtures/ntc/`
vêm do mesmo commit (pasta `tests/`). O parser é o crate `textfsm-core`
(MIT OR Apache-2.0).

## ripgrep (programa embutido em `bundled-tools`)

`bundled-tools/rg.exe` é o binário oficial do
[ripgrep](https://github.com/BurntSushi/ripgrep) 15.2.0 para Windows x86_64
(`ripgrep-15.2.0-x86_64-pc-windows-msvc.zip`, SHA-256
`71b2fef860abe467217a538ff31de02f5258807c0129f771846f87bd029aafc5`, conferido
com o `.sha256` da release), sem alteração. Licença dupla Unlicense ou MIT, ©
Andrew Gallant; os textos estão em `bundled-tools/LICENSE.ripgrep`. A ferramenta
`grep` o usa antes de um `rg` do PATH, e o `shell` o encontra no PATH junto com
os outros programas de `bundled-tools`.

## Pendente

Um instalador precisa juntar os textos completos das licenças
(`LICENSE-*`) no pacote. Ainda não existe instalador.

## Plugins da loja `zerith` (baixados sob demanda, não embutidos)

`.claude-plugin/marketplace.json` só aponta para os repositórios abaixo; nada
deles vem no binário. Cada plugin é baixado do repositório original quando o
usuário instala e mantém a licença de lá.

| Plugin | Repositório | Licença |
| --- | --- | --- |
| claude-bughunter | https://github.com/elementalsouls/Claude-BugHunter | MIT (código) + CC BY 4.0 (conteúdo) |
| cli-anything | https://github.com/HKUDS/CLI-Anything | Apache-2.0 |
| stitch-skills | https://github.com/google-labs-code/stitch-skills | Apache-2.0 |
| astryx | https://github.com/meta/astryx | MIT |
| billion-context | https://github.com/ranxianglei/billion-context | MIT + termo de atribuição (skill escrita pelo Zerith em `plugins/billion-context`) |
