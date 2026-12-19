---
name: python-backend-service
description: >
  Use when writing, reviewing or fixing a Python backend API or worker service (FastAPI, Pydantic v2,
  httpx, SQLAlchemy 2.0, Alembic, uv, pytest, ruff): lifespan shutdown, Annotated Depends, async vs
  sync route rules, explicit timeouts, structured errors, response models, async integration tests,
  mypy/basedpyright and security audits.
  Use ao escrever, revisar ou corrigir uma API ou serviço backend em Python (FastAPI, Pydantic v2,
  httpx, SQLAlchemy, Alembic, uv, pytest, ruff): lifespan, injeção com Annotated/Depends, async
  correto, timeouts, erros estruturados, testes com ASGITransport e verificação estática.
  Triggers: python, fastapi, pydantic, uvicorn, httpx, sqlalchemy, alembic, uv, pyproject.toml,
  pytest, ruff, mypy, basedpyright, bandit, pip-audit, async def.
category: software-development
---

# Serviço backend em Python

*(Alinhado às convenções oficiais do `fastapi/fastapi` skill, Pydantic v2 e execução segura em produção.)*

## Antes de editar
- Confira `pyproject.toml`, gerenciador (`uv`, `poetry` ou `venv`), versão do Python (3.11+/3.12+) e se o projeto usa FastAPI/Pydantic v2, SQLAlchemy 2.0 async ou sync.
- Organize por domínio/feature (`router.py`, `schemas.py`, `service.py`, `models.py`) em vez de concentrar tudo em `main.py`.

## Lifespan, rotas e injeção de dependência
- **Use `lifespan`** (`@asynccontextmanager`) para abrir e fechar pools/clientes HTTP; nunca use `@app.on_event("startup"/"shutdown")`.
- **Regra `async def` vs `def`**: use `async def` **somente** para I/O verdadeiramente assíncrono (`httpx.AsyncClient`, driver async de banco, `asyncio.sleep`). Para código bloqueante (driver sync, `requests`, I/O de disco ou CPU), use `def` comum para o FastAPI rodar no threadpool.
- **Injeção com `Annotated` + `Depends`**: centralize sessão de banco, cliente HTTP, autenticação e config em dependências reutilizáveis. Não instancie pools ou clientes globais soltos por função.

```python
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Annotated

import httpx
from fastapi import Depends, FastAPI

@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    async with httpx.AsyncClient(timeout=httpx.Timeout(15.0, connect=5.0)) as client:
        app.state.http = client
        yield

app = FastAPI(lifespan=lifespan)

def get_http() -> httpx.AsyncClient:
    return app.state.http

HttpClient = Annotated[httpx.AsyncClient, Depends(get_http)]
```

## Schemas, validação e respostas (Pydantic v2)
- Use `model_config = ConfigDict(...)`, `@field_validator` e `@model_validator` (nunca `@validator` ou `class Config` da v1).
- Agrupe query params, headers ou cookies relacionados em modelos Pydantic quando houver validação compartilhada.
- Declare sempre `response_model=...` (ou retorno tipado com schema Pydantic) — nunca devolva entidade ORM crua ou `dict` contendo hash de senha, token ou campo interno.

## Timeouts, banco, erros e segurança
- **Timeout obrigatório**: toda chamada externa (`httpx`, `requests`, banco, SSH, RPC) precisa de timeout explícito.
- **SQL e migrations**: sempre queries parametrizadas / ORM; alterações de schema via migrations (Alembic), nunca alterando banco de produção ad hoc.
- **Erros e logs**: trate exceções específicas (nunca `except:` nu nem `except Exception: pass`), devolva JSON estruturado com status HTTP correto e **não vaze stacktrace** em 5xx. Use `logging` estruturado sem segredos, tokens ou senhas.
- **Config fail-closed**: leia segredos via `pydantic-settings` / env; falhe na inicialização se ausentes (sem fallback hardcoded como `or "dev"`).
- **Concorrência limitada**: limite chamadas paralelas com `asyncio.Semaphore` em `asyncio.gather`/TaskGroup.

## Testes e verificação
- Testes assíncronos de API com `pytest` + `httpx.AsyncClient(transport=ASGITransport(app=app), base_url="http://test")` e `app.dependency_overrides` para isolar banco/externos.
- Rode: `ruff check`, `mypy` ou `basedpyright`, `pytest`.
- Quando instalado: `pip-audit` e `bandit -r src/` para dependências e padrões inseguros.

## Não faça
- Não chame `requests`, `urllib.request`, `time.sleep()`, `subprocess.run()` ou `open()` bloqueante dentro de `async def`.
- Não use argumentos default mutáveis (`def f(items=[]):`).
- Não use `except:` nu, `except: pass`, `pickle.loads`, `yaml.load` sem `SafeLoader`, `shell=True` ou `verify=False`.
- Não monte SQL com f-string ou concatenação (`+`).
- Não misture `allow_credentials=True` com `allow_origins=["*"]` no `CORSMiddleware`.
