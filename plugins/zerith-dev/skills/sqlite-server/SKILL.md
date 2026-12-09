---
name: sqlite-server
description: >
  Use when a server, daemon or app writes to SQLite from more than one place (API, collector,
  rollup or cleanup job): "database is locked", SQLITE_BUSY (5), busy snapshot (517),
  SQLITE_LOCKED (6), WAL, transactions, migrations, backup while running, retention.
  Use quando um servidor, daemon ou app grava em SQLite de mais de um lugar (API, coletor, job
  de consolidação ou limpeza): "database is locked", WAL, transações, migrações, backup com o
  serviço rodando, retenção.
  Triggers: sqlite, database is locked, sqlite_busy, 517, wal, busy_timeout, begin immediate,
  _txlock, modernc, go-sqlite3, rusqlite, better-sqlite3, vacuum, migração, rollup.
category: software-development
---

# SQLite em servidor

## Por que trava
- SQLite tem **um escritor por vez**. Com WAL, leitores rodam junto com o escritor, mas escritores ainda fazem fila.
- `database is locked` / `SQLITE_BUSY` (5): outra conexão segurou a escrita mais que o `busy_timeout`. Sem `busy_timeout`, falha na hora.
- **517 (`SQLITE_BUSY_SNAPSHOT`)**: em WAL, uma transação que começou lendo (`BEGIN` comum, deferida) tenta gravar depois que outra conexão confirmou. A leitura dela ficou velha e esperar não resolve: aumentar o `busy_timeout` não muda nada. A correção é começar com `BEGIN IMMEDIATE` toda transação que lê e depois grava.
- `SQLITE_LOCKED` (6): conflito dentro da mesma conexão (um cursor de leitura aberto enquanto ela mesma grava), não entre conexões.

## Toda conexão
```sql
PRAGMA journal_mode = WAL;     -- fica gravado no arquivo
PRAGMA busy_timeout = 5000;    -- por conexão
PRAGMA synchronous = NORMAL;   -- seguro com WAL
PRAGMA foreign_keys = ON;      -- por conexão
```
Num pool, cada conexão nova precisa dos pragmas: ponha no DSN.
- Go, `modernc.org/sqlite`: `file:app.db?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)&_pragma=foreign_keys(1)&_txlock=immediate`
- Go, `mattn/go-sqlite3`: `file:app.db?_busy_timeout=5000&_journal_mode=WAL&_foreign_keys=on&_txlock=immediate`
- Rust, rusqlite: `conn.busy_timeout(..)`, `conn.pragma_update(..)`, `conn.transaction_with_behavior(TransactionBehavior::Immediate)`
- Python: `sqlite3.connect(path, timeout=5, isolation_level=None)` e `BEGIN IMMEDIATE` explícito

## Transações
- Lê e grava na mesma transação (confere e insere, agrega e grava, consolidação): `BEGIN IMMEDIATE`, ou `_txlock=immediate` no DSN para todas.
- Transação de escrita curta: calcule antes; nada de rede (SNMP, HTTP) dentro dela.
- Muitas linhas: uma transação e um statement preparado, não um commit por linha.
- Upsert em vez de select e insert: `INSERT ... ON CONFLICT(chave) DO UPDATE SET v = excluded.v`.
- Um escritor: uma conexão só para escrita (Go: um `*sql.DB` de escrita com `SetMaxOpenConns(1)` e outro de leitura) ou uma goroutine/thread que recebe as gravações por fila.
- Feche o que leu (`rows.Close()` em Go): leitura aberta segura uma transação e impede o checkpoint do WAL.

## Jobs de consolidação e limpeza
- Apague em lotes curtos: `DELETE FROM amostra WHERE rowid IN (SELECT rowid FROM amostra WHERE ts < ? LIMIT 5000)`, em laço, cada lote numa transação (o `DELETE ... LIMIT` direto não existe no SQLite padrão).
- Índice na coluna de tempo usada pela retenção e pelas consultas por período.
- WAL que só cresce: alguma leitura nunca fecha. Ache-a; `PRAGMA wal_checkpoint(TRUNCATE)` num momento calmo.

## Migrações
- Versão em `PRAGMA user_version`; cada migração numa transação; migrações embutidas no binário.
- Adicionar coluna: `ALTER TABLE ... ADD COLUMN`. Remover ou renomear: SQLite 3.35/3.25 ou mais; antes disso, recrie a tabela (nova, copia, apaga, renomeia) numa transação, com `foreign_keys` desligado.

## Backup com o serviço rodando
- Nunca `cp` do `.db` com o serviço no ar: commits recentes estão no `-wal`, e a cópia sai inconsistente.
- `sqlite3 app.db ".backup '/var/backups/app.db'"` ou `VACUUM INTO '/var/backups/app.db'` (SQLite 3.27 ou mais); ou pare o serviço e copie a pasta inteira (`.db`, `-wal`, `-shm`).
- Confira: `sqlite3 /var/backups/app.db "PRAGMA integrity_check"` responde `ok`.

## Provar a correção
- Teste com escritor concorrente: uma transação lê, outra conexão confirma no meio, a primeira grava. Sem `IMMEDIATE` falha com 517 ou 5; com ele passa. Rode o teste antes da correção e veja falhar.
- Em produção: conte as linhas de erro no log antes e depois do deploy (`grep -c 'database is locked'`).

## Não faça
- Não "resolva" 517 aumentando o `busy_timeout`: não muda nada.
- Não deixe banco SQLite em pasta de rede (SMB, NFS): o lock não funciona.
- Não compartilhe uma conexão entre threads sem o pool ou um mutex cuidar.
