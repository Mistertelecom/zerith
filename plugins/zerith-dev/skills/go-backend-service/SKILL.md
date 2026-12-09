---
name: go-backend-service
description: >
  Use when writing or fixing a Go backend or daemon (HTTP API, collectors, pollers, workers):
  context and graceful shutdown, bounded worker pools, HTTP timeouts, errors and logs, tests
  with -race, static builds for Linux/Alpine, version in the binary, embedded migrations.
  Use ao escrever ou corrigir um servidor ou daemon em Go (API HTTP, coletores, workers):
  parada limpa, pool de workers, timeouts, testes com -race, build estático para Linux/Alpine.
  Triggers: go, golang, go.mod, goroutine, context, net/http, worker, ticker, go test, go vet,
  race, cgo, cross-compile, alpine, embed, slog.
category: software-development
---

# Serviço backend em Go

## Antes de editar
- `go version`, `go env GOOS GOARCH CGO_ENABLED`, e o `go.mod` (módulo, versão do Go, dependências). Use o Go do projeto (há projetos com toolchain própria numa pasta `tools/`), não outro do PATH.
- `cmd/<app>/main.go` só liga as partes; a lógica fica em `internal/<pacote>`. Comando novo, rota nova, coletor novo: no pacote dele, não no `main`.

## Parada limpa
```go
ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
defer stop()
srv := &http.Server{Addr: addr, Handler: h, ReadHeaderTimeout: 10 * time.Second,
    ReadTimeout: 30 * time.Second, WriteTimeout: 60 * time.Second, IdleTimeout: 120 * time.Second}
go func() {
    if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
        slog.Error("http", "err", err); stop()
    }
}()
<-ctx.Done()
sctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
defer cancel()
_ = srv.Shutdown(sctx)
```
- Toda goroutine recebe o `ctx` e sai no `ctx.Done()`; espere todas (`sync.WaitGroup` ou `errgroup`) antes de fechar o banco.
- Toda chamada externa (SNMP, ICMP, HTTP, banco) com prazo próprio: `context.WithTimeout` por chamada.
- `SIGTERM` é o que systemd e OpenRC mandam no stop: sem tratar, o serviço morre no meio de uma gravação.

## Coletores e workers
- Pool fixo: N workers lendo de um canal de jobs. Nada de uma goroutine por equipamento a cada ciclo sem limite.
- `time.Ticker` por intervalo; se o ciclo anterior ainda roda, pule este (`select` com `default` num semáforo), não empilhe.
- Espalhe o início (jitter) para não consultar todos os equipamentos no mesmo segundo.
- Resultados vão para um escritor só (canal para uma goroutine que grava em lote): é o que o SQLite pede (`sqlite-server`).
- `recover` por job, com log: um equipamento com resposta estranha não derruba o daemon.

## Erros e logs
- Erro com contexto: `fmt.Errorf("coleta %s: %w", dev, err)`; compare com `errors.Is` e `errors.As`.
- `log/slog` com chave e valor (equipamento, operação, duração). Community, senha e token nunca no log.
- O mesmo erro do mesmo equipamento a cada ciclo: registre uma vez a cada N minutos, com a contagem.

## Testes
- `go vet ./...`, `go test ./...` e `go test -race ./...`. O `-race` precisa de CGO ligado e, no Windows, de um compilador C; sem eles, diga que o `-race` não rodou.
- Tabela de casos; `httptest.NewServer` para handler; relógio injetado para testar ticker e retenção sem esperar.
- Bug de concorrência: primeiro o teste que reproduz (duas goroutines), visto falhando; depois a correção.

## Build para o servidor
- Binário estático: `CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags "-s -w -X main.version=<versão>" -o out/<app> ./cmd/<app>`.
- `CGO_ENABLED=0` descarta dependência em C: SQLite tem de ser Go puro (`modernc.org/sqlite`), não `mattn/go-sqlite3`.
- Confira: `file out/<app>` diz "statically linked"; `out/<app> -version` (ou um endpoint) diz a versão. É assim que o deploy prova o que está rodando.
- Deploy no servidor: `linux-server-admin`.

## Embutir
- `//go:embed migrations/*.sql` com `embed.FS` (e os assets da web). O caminho é relativo à pasta do pacote, sem `..`.

## Não faça
- Não ignore o erro de `Commit`, `Close` ou `Flush` numa escrita.
- Não use `http.Get` nem `http.DefaultClient` para chamada externa: não têm timeout.
- Não compartilhe `map` entre goroutines sem mutex (o `-race` acha).
- Não chame `log.Fatal` fora do `main`: pula os `defer` e a parada limpa.
