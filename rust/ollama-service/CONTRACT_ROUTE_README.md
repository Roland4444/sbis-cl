# Contract chunk collector — v0.6.4-contract-chunks-early-stop-5

Based on the full early-stop-4 project. Replace the three src files or
extract the complete project over the existing project. Keep `.env` and `models/`.

- Contract context: 21,000 tokens. Contract/chunk output cap: 2,048 tokens.
  Invoice context/output unchanged (8,192/2,048).
- Whole-document path up to 48,000 chars, with existing context-error fallback.
  Chunk size: 16,000 Unicode characters, overlap 1,500.
- Required for early stop: type, own number/date, subject. Supplement/specification
  additionally requires base_number. Non-contract classification may stop immediately.
- All optional missing fields are requested opportunistically in processed chunks.
  Amount, currency, payment terms, base_date and effective dates never keep the
  loop running by themselves. Standalone contract appendices do not trigger inference.
- Existing merge, validation and JSON format retained. Unresolved fields stay null.
  Full scan exhaustion retains previous finish validation (type and own number/date).
  Lisp still checks base number for supplements/specifications.
- Early stop is extraction, not exhaustive verification. Optional data or conflicts
  in skipped text may be missed. No changes to Lisp, queues, Protobuf, DSL or invoices.
- Offline tests cover one-call completion despite optional nulls, two-call completion
  when subject is in the second chunk, exhaustion if a required field is missing,
  and non-overwriting/appendix behavior.

Run:
```
cargo test --release --bin ollama-service contract_ -- --nocapture
cargo run --release --bin ollama-service
```
Expected build: `v0.6.4-contract-chunks-early-stop-5`.
Look for `contract_num_ctx=21000`, `chunk_num_predict=2048`,
`chunk_chars=16000`, `strategy=collect_required_early_stop`,
and `[CONTRACT EARLY STOP] ... reason=required_fields_resolved`.
Rust compiler unavailable in preparation environment; tests not executed there.
