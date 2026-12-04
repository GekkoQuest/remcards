# Acme App Engineering Guidelines (Baseline AGENTS.md)

Welcome to the Acme App monorepo. All AI assistants must carefully follow these comprehensive guidelines on every session.

## 1. Package Management & Build Workflows
This repository uses `pnpm` as its exclusive package manager for all TypeScript and JavaScript services. Never run `npm install`, `npm test`, `yarn`, or `npx` because lockfile drift breaks deterministic CI builds on Linux and Windows. Always run `pnpm test` for unit tests, `pnpm build` for production builds, and `pnpm typecheck` before opening pull requests. When working on Rust crates, never run `cargo test` across the entire workspace because the `e2e` integration suite requires a local Docker daemon and Postgres cluster and will hang indefinitely; instead always scope to the crate you are editing such as `cargo test -p auth`.

## 2. Authentication & JWT Refresh Subsystem
Authentication logic lives under `src/auth/jwt.rs` and route handlers live in `src/routes/auth.rs`. We use short-lived access tokens paired with rotating refresh tokens stored in Redis. Every call to `rotate_refresh_token` issues a brand new refresh token and invalidates the previous one. If a previously rotated refresh token is presented again, our security invariant requires immediately revoking the entire token family via `revoke_family` to mitigate token theft. Never cache decoded `Claims` past `exp - 30` seconds because clock skew between edge workers and origin nodes will cause silent 401 failures. Always verify callers in `src/routes/auth.rs` when changing return types on `verify_access_token` or `rotate_refresh_token`.

## 3. Billing & Stripe Webhooks
Stripe webhook ingestion is implemented in `src/billing/webhook.ts`. Webhook signatures must always be verified using the raw request body buffer before any JSON body parser runs — calling `JSON.stringify(req.body)` changes whitespace and breaks HMAC verification in production. All webhook handlers must be strictly idempotent using the Stripe event ID stored in the `processed_events` table with a 72-hour TTL. Transient failures must enqueue a retry via `enqueueRetry` using `RetryPolicy` exponential backoff (base 500ms, max 5 attempts) rather than returning HTTP 500 directly on duplicate deliveries.

## 4. Python Dead-Letter Retry Worker
The asynchronous dead-letter worker lives in `src/workers/retry.py`. Never use `time.sleep` inside async coroutine paths in `RetryWorker`; always use `asyncio.sleep` with jitter computed by `backoff_delay`. Database sessions inside `process_dead_letter` must be closed inside a `finally` block or async context manager to prevent pool exhaustion under burst retries. Run Python tests exclusively via `uv run pytest` and linting via `uv run ruff check .`.

## 5. Database Migrations & Schema Conventions
All SQL migrations live in `migrations/` and are applied sequentially using `sqlx migrate run`. Never edit an already-merged migration file because checksum verification will fail in staging and production deployments. Always add a corresponding down migration and test rollback locally. Avoid `ALTER TABLE ... ADD COLUMN ... DEFAULT` locks on tables exceeding 10M rows without `NOT VALID` constraints first.

## 6. Frontend Styling & State Conventions
The web frontend uses React 19 with strict mode enabled and Tailwind CSS v4. Never introduce CSS-in-JS runtime libraries or inline hex colors; always reference design tokens defined in `styles/tokens.css`. Keep server state inside TanStack Query caches with explicit staleTime values and never mirror remote API responses into global Zustand stores.

## 7. Observability, Logging & Error Handling
All backend services emit structured JSON logs to stdout. Never log raw authorization headers, JWT tokens, Stripe webhook secrets, or customer PII. Every external HTTP call must propagate the `x-request-id` correlation header and enforce explicit connect and read timeouts (maximum 5 seconds for synchronous API paths).

## 8. CI/CD & Release Checklist
Before merging any pull request, ensure formatting (`cargo fmt --check`, `pnpm lint`, `uv run ruff check .`), typechecking (`pnpm typecheck`), and unit tests pass locally. Release tags follow Semantic Versioning (`vMAJOR.MINOR.PATCH`) and trigger automated builds in `.github/workflows/release.yml`. Never push directly to `main`.
