# Release, instalação e desinstalação

Este documento descreve os artefatos publicados pelo workflow
`.github/workflows/zerith-release.yml`, o fluxo de instalação/atualização e o
que ainda falta para assinatura de SO. Onde não há evidência executada, está
dito.

## Notas da versão

Toda versão precisa de uma seção `## X.Y.Z` no `CHANGELOG.md`, com os mesmos
pontos em `### Português` e `### English`: só o que é novo, melhorou, foi
corrigido ou saiu, do ponto de vista de quem usa. `release.mjs` e o workflow
param sem ela. O texto vai para a página da release e abre no app uma vez
depois da atualização.

## O que sai no pacote

| Plataforma | Arquivo | Conteúdo |
| --- | --- | --- |
| Windows (CLI) | `zerith-<tag>-windows-x86_64.zip` + `.sha256` + `.sig` | `zerith.exe`, `bundled-skills/`, `bundled-plugins/` |
| Windows (Desktop) | `Zerith_<ver>_x64-setup.exe` + `.sha256` + `.sig` | Instalador NSIS do `zerith-desktop` (Tauri 2) assinado com Ed25519 |
| Linux (CLI) | `zerith-<tag>-linux-x86_64.tar.gz` + `.sha256` + `.sig` | `zerith`, `bundled-skills/`, `bundled-plugins/` |
| macOS (CLI) | `zerith-<tag>-macos-<arch>.tar.gz` + `.sha256` + `.sig` | `zerith`, `bundled-skills/`, `bundled-plugins/` |

Cada arquivo portátil traz também README, LICENSE, avisos de terceiros e estes
docs. As pastas `bundled-skills` e `bundled-plugins` são as skills e os plugins
oficiais que vêm com o Zerith: a cada início, o CLI (como a janela do desktop)
instala as skills novas desativadas, instala e ativa os plugins oficiais e
atualiza no lugar os que mudaram de versão, sem recolocar o que você removeu.
O CLI que vem com o instalador (`bundled-tools\zerith.exe`) usa as pastas do
app, ao lado de `bundled-tools`.

O instalador desktop NSIS no Windows e os pacotes do CLI são usados pelo
atualizador (`crates/zerith-update`: o botão da janela e `zerith update`), que
verifica obrigatoriamente tanto o `.sha256` quanto a assinatura Ed25519
(`.sig`) contra a chave pública embutida no binário.

O workflow `.github/workflows/zerith-release.yml` roda, na matriz
`windows-latest`, `ubuntu-latest`, `macos-latest`: `cargo test --workspace`,
`cargo build --release -p zerith-cli`, empacota os arquivos portáteis, e no
Windows constrói e assina o instalador NSIS do `zerith-desktop`. Numa tag
`zerith-v*`, um job final cria um **rascunho** de release no GitHub com os
arquivos e as limitações conhecidas; uma execução manual só gera artefatos.
A release sai mesmo sem o macOS (o GitHub nem sempre entrega a máquina): os
arquivos de Windows e Linux são obrigatórios, e `gh run rerun <id> --failed`
anexa os do macOS depois.

O IPA vem do workflow `ios.yml` (`gh workflow run ios.yml --ref main`, depois
`gh run download <id> -n zerith-ios-ipa`). Para anexá-lo à release e atualizar
`apps/ios/source.json`:

```bash
node scripts/publish-ios.mjs zerith-vX.Y.Z caminho/Zerith-vX-Y-Z-unsigned.ipa "o que mudou"
```

## Instalação

- **Windows (desktop):** execute `Zerith_<ver>_x64-setup.exe` (instalador NSIS
  com atalho, desinstalador e atualização automática assinada).
- **Portátil (CLI):** descompacte a pasta inteira (o executável com
  `bundled-skills` e `bundled-plugins` ao lado dele) e rode:

```bash
./zerith doctor        # cria o banco, roda integrity_check
```

Os dados ficam fora da pasta dos binários, então apagar a pasta desinstala sem
perder conversas. Para apagar tudo, apague também a raiz de dados:

| SO | Raiz |
| --- | --- |
| Windows | `%APPDATA%\Zerith` |
| macOS | `~/Library/Application Support/Zerith` |
| Linux | `$XDG_DATA_HOME/zerith` ou `~/.local/share/zerith` |

`ZERITH_HOME` sobrescreve a raiz: é assim que se roda portátil num pendrive.

## Atualização

`zerith update` faz como o `claude update`: pergunta ao GitHub qual é a última
release e, se for mais nova, instala. O CLI que veio com o instalador do Windows
(`%LOCALAPPDATA%\Zerith\bundled-tools\zerith.exe`) roda o instalador assinado,
que troca o app e o CLI juntos; um CLI de pacote portátil baixa o pacote da sua
plataforma e troca o próprio executável (no Windows o antigo fica como
`zerith.exe.old` até a próxima atualização) e as pastas `bundled-skills` e
`bundled-plugins` ao lado dele; o início seguinte atualiza os plugins oficiais
na raiz de dados. Nada é trocado sem conferir o
`.sha256` e a assinatura Ed25519. `zerith update --check` só informa.

À mão: substituir os binários. O banco é migrado na abertura: as migrações são
versionadas (`schema_migrations`) e aplicadas em ordem, dentro de transação.
Uma versão mais nova do schema **não** abre em um binário mais antigo — o
`doctor` diz a versão em vez de falhar em silêncio.

Antes de atualizar, `zerith backup` tira uma cópia consistente pela API do
SQLite (nunca cópia de arquivo WAL vivo). `zerith restore <arquivo>` exige
`integrity_check` no backup e salva o banco atual como
`before-restore-<stamp>.db` antes de trocar.

## Assinatura do auto-updater (Ed25519)

O instalador Windows (`Zerith_<ver>_x64-setup.exe`) carrega uma assinatura
Ed25519 destacada (`.sig`) sobre a mensagem canônica:

```text
zerith-update-v1
version=<versão>
file=<nome-do-instalador>
sha256=<digest-sha256-hex>
```

Como configurar as chaves uma única vez:

1. Gere o par de chaves localmente:
   ```bash
   node scripts/sign-update.mjs keygen
   ```
2. Cole o valor de `ZERITH_UPDATE_PUBKEY` (32 bytes em base64) em
   `crates/zerith-desktop/update-pubkey.txt` e commite no repositório.
3. Cadastre o valor de `ZERITH_UPDATE_SIGNING_KEY` nos Secrets do GitHub
   (**Settings -> Secrets and variables -> Actions**). **Nunca commite a chave
   privada.**

No release (`zerith-v*`), o workflow valida que `ZERITH_UPDATE_SIGNING_KEY`
corresponde a `update-pubkey.txt`, embute a chave pública no binário via
`ZERITH_UPDATE_PUBKEY` e gera + verifica `.sha256` e `.sig`. Se `.sig` ou
`.sha256` estiverem ausentes ou inválidos — ou se o build não tiver chave
pública configurada — o auto-updater falha fechado e recusa instalar.

**Assinatura de SO (Authenticode / Gatekeeper):** ainda não há certificado
Authenticode do Windows nem notarização do macOS, então o SmartScreen/Gatekeeper
pode exibir aviso na primeira instalação manual. Para atualizações feitas pelo
próprio app, a assinatura Ed25519 garante autoria e integridade contra a chave
pública embutida.

## Benchmarks

`zerith bench` roda em banco descartável dentro de `ZERITH_HOME` e imprime:

| Medida | Windows, dev build, -j 1 |
| --- | --- |
| `db_open_and_migrate` | 15.38 ms |
| `append_1000_messages` | 138.44 ms (0.14 ms cada) |
| `page_50_messages` | 0.20 ms |
| `recall_200_facts` | 0.59 ms (12 hits) |
| `db_size` | 212992 bytes |
| `rss_after_load` | 8048 KB |

Build de desenvolvimento, não release; os números servem de linha de base, não
de promessa. Tempo de CPU não é medido: o host não tem chamada portátil de
CPU-time no `std` e inventar um número seria pior que documentar o proxy (tempo
de parede).

## Idle

A janela não usa polling. Ela acorda por evento do turno (`AppHandle::update`)
e por clique; um turno em voo roda em thread própria e termina sozinho.

## O que falta para assinatura de SO e desktop multiplataforma

1. Assinatura de código do sistema operacional (Windows Authenticode e notarização macOS).
2. Instaladores desktop (`zerith-desktop`) com entrada de menu e pacote nativo para Linux e macOS.
3. Rodar testes manuais da UI em Linux e macOS de verdade (em CI e localmente hoje o app desktop roda em Windows; Linux/macOS verificam build/CLI).
