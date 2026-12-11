# Bitrix-service — consolidated source, 2026-12-10

Source assembly: `rust.zip` (bitrix-service 0.5.0),
`bitrix-service-stable-rollback-no-vat.zip`, then
`contract-lab-1140-dsl-runtime-no-python.zip` (Rust subtree only).
No service source changes relative to these overlays. README and .env.example
are updated to describe the consolidated package.

## Install

The ZIP paths are relative to the repository root (`rust/bitrix-service/`).
Stop the running service before replacing files. Keep the existing `.env`
with real settings, the PostgreSQL data, queues and Lisp spool. The archive
contains no real `.env`, build output or Python scripts. New installations
can copy `.env.example` to `.env` and fill in their own settings.

Run from `rust/bitrix-service`:

```sh
cargo test --release --test invoice
cargo test --release --test contract_1140
cargo build --release --locked
```

Compilation and live REST/AMQP tests have not been performed in the assembly
environment: Cargo is unavailable there. This is the latest consolidated
source from the supplied archives, not a new tested release.

## Invoice route (unchanged)

Default `mapping/invoice.dsl`: entityTypeId 1134, category 72,
`DT1134_72:NEW`. The stable invoice protobuf and mapping have no new VAT
amount field. Existing `.env` and test-write restrictions remain applicable.
Without the contract flags, normal startup is unchanged:

```sh
cargo run --release --bin bitrix-service
```

## Contract route (experimental)

`mapping/contract.dsl`: entityTypeId 1140, category 74,
`DT1140_74:NEW`, assignee 516. Runtime mapping rules are interpreted by
`src/contract_mapping.rs`. `src/contract.rs` implements REST metadata checks,
write authorization, deduplication and read-back. Both routes use the
existing AMQP queues and distinguish requests by message type.

Read-only schema and mapping checks (do not need AMQP or PostgreSQL):

```sh
cargo run --release --bin bitrix-service -- --contract-inspect-schema
cargo run --release --bin bitrix-service -- --contract-check-mapping
```

Enable contract dry-run while keeping the configured invoice mode:

```sh
cargo run --release --bin bitrix-service -- --contract-test
```

Enable test contract writes only after schema checks pass, and after confirming
that test CRM robots cannot start unwanted workflows. Set `BITRIX_MODE=test-write`,
`ALLOW_TEST_WRITE=YES` and the appropriate `BITRIX_ALLOWED_PAYER_INNS` in `.env`:

```sh
cargo run --release --bin bitrix-service -- --contract-test --allow-contract-write
```

Note: `--contract-test` by itself disables contract writes, not invoice writes.
Use `BITRIX_MODE=dry-run` to disable both routes' writes.

The `mapping/contract-1078.example.dsl` file is a future production example,
not an active configuration. Its stage is a placeholder, and CRM metadata
and all permissions must be verified before any production write. Do not set
`ALLOW_CONTRACT_PRODUCTION_WRITE=YES` during the pilot.

The corresponding Lisp contract test modules and fixtures are distributed in
`contract-lab-1140-dsl-runtime-no-python.zip`; this archive contains the full
Rust Bitrix-service only.
