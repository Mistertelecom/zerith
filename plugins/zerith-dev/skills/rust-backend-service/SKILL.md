---
name: rust-backend-service
description: >
  Use when writing, reviewing or fixing a Rust backend or HTTP/worker service (Axum, Tokio, Tower,
  SQLx): extractor order, FromRef state, typed IntoResponse errors without leaking internals,
  graceful shutdown on SIGTERM, spawn_blocking, bounded concurrency, timeouts, oneshot tests,
  clippy and audit checks.
  Use ao escrever, revisar ou corrigir um backend ou daemon em Rust (Axum, Tokio, Tower, SQLx):
  ordem de extractors, estado com FromRef, erros tipados sem vazar detalhes internos, parada limpa,
  spawn_blocking, concorrência limitada, timeouts e testes com oneshot.
  Triggers: rust, cargo, Cargo.toml, axum, tokio, tower, sqlx, reqwest, tracing, thiserror,
  anyhow, spawn_blocking, IntoResponse, FromRef, oneshot, cargo clippy, cargo audit.
category: software-development
---

# Serviço backend em Rust

*(Baseado nas convenções modernas de Axum 0.8+, Tokio, Tower e SQLx, no mesmo formato enxuto de `go-backend-service`.)*

## Antes de editar
- Leia `Cargo.toml` (edition, MSRV, versão do `axum`/`tokio`/`sqlx`, features e `[lints]` do workspace).
- No Axum 0.8+, parâmetros de rota usam `{id}` e `{*path}` (não `:id` nem `/*path`).
- `src/main.rs` apenas carrega config, inicializa `tracing`/pool e sobe o servidor; lógica de domínio e handlers ficam em módulos próprios.

## Extractors, estado e erros
- **Ordem de extractors**: não-consumidores primeiro (`State`, `Path`, `Query`, `HeaderMap`, `Extension`); consumidor de body por último (`Json`, `Bytes`, `String`, `Form`) — só existe um consumidor do body por handler.
- **Estado enxuto**: use `#[derive(Clone)] AppState` com `Arc` / pools thread-safe e `FromRef<AppState>` para handlers pedirem só a dependência que usam.
- **Erros tipados sem vazar internos**: centralize em `enum AppError` (`thiserror` para domínio, `anyhow::Error` só na borda/5xx) implementando `IntoResponse`. Em 5xx, registre o detalhe com `tracing::error!(%err, ...)` e devolva mensagem genérica ao cliente.

```rust
pub enum AppError {
    NotFound(String),
    BadRequest(String),
    Unauthorized,
    Internal(anyhow::Error),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".into()),
            Self::Internal(err) => {
                tracing::error!(%err, "unhandled server error");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal server error".into())
            }
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}
```

## Concorrência, I/O e timeouts
- **Não bloqueie o runtime Tokio**: I/O síncrono (`std::fs`), `std::thread::sleep`, criptografia/compressão pesada ou drivers síncronos vão em `tokio::task::spawn_blocking`.
- **Concorrência limitada**: use `tokio::sync::Semaphore` ou canais `mpsc::channel(capacidade)` limitados em vez de `tokio::spawn` ilimitado por item/requisição.
- **Timeouts obrigatórios**:
  - HTTP client: `reqwest::Client::builder().timeout(Duration::from_secs(15)).connect_timeout(Duration::from_secs(5)).build()?` (evite `reqwest::Client::new()`).
  - HTTP server: camada `tower_http::timeout::TimeoutLayer` + `RequestBodyLimitLayer` + `TraceLayer`.
- **Banco**: sempre queries parametrizadas (`sqlx::query!` / `.bind(...)`). Para SQLite, siga também `sqlite-server` (WAL, `BEGIN IMMEDIATE`, escritor único quando aplicável).

## Parada limpa
- Sempre trate `Ctrl+C` e `SIGTERM` (Unix) com `axum::serve(listener, app).with_graceful_shutdown(shutdown_signal())` e feche pools/workers antes de sair.
- Em tarefas em background, passe `CancellationToken` (ou canal de shutdown) e aguarde conclusão no encerramento.

## Logs e segurança
- Use `tracing` estruturado com campos (`request_id`, `route`, `duration_ms`). Nunca logue senha, token, cookie ou payload sensível.
- Segredos obrigatórios vêm do ambiente/cofre e **falham fechado** se ausentes (sem fallback hardcoded).
- CORS explícito (nunca wildcard `*` com `allow_credentials(true)`).

## Testes e verificação
- **Rotas sem porta**: teste o `Router` com `tower::ServiceExt::oneshot(request)` — rápido, paralelo e isolado.
- Rode: `cargo clippy --all-targets -- -D warnings`, `cargo test` (ou `cargo nextest run`).
- Quando instalado: `cargo audit` e `cargo deny check` para vulnerabilidades e licenças.

## Não faça
- Não use `.unwrap()` / `.expect()` em caminho de requisição ou dados externos (retorne `Result` e `?`).
- Não use `std::fs` ou `std::thread::sleep` diretamente dentro de `async fn`.
- Não monte SQL com `format!` nem chame shell (`sh -c`) com strings interpoladas.
- Não engula erros com `let _ = ...` em commit, envio crítico ou escrita de arquivo/banco.
