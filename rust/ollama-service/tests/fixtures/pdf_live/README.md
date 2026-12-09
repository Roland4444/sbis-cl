# Direct PDF regression tests (v0.6.3)

Extract this combined patch into the existing sbis-cl repository root.
The archive includes v0.6.3 Cargo.toml, unchanged v0.6.2 combo.rs, parallel PDF preparation, direct handler, fixtures, and report script. Run commands from rust/ollama-service (Windows Git Bash).
The version bump changes scheduling and diagnostics only; schema, model prompts, consensus and expected fields are preserved.

## Run

Production `.env`: set `COMBO_EXECUTION_MODE=parallel_prepare` (default when absent: `sequential`). Keep `OCR_WORKERS=2`. Do not duplicate settings. `OLLAMA_PDF_MODE=combo` is required. In production `.env` remains authoritative.

- `bash run-pdf-tests.sh benchmark live_pdf_etm_two_pages_full` compares one two-page FULL case in both modes. Both modes are run even if a test fails. The benchmark uses a test-only environment override without modifying `.env`.
- `bash run-pdf-tests.sh benchmark` compares all five cases, ten real inference requests in total.
- `bash run-pdf-tests.sh sequential` / `bash run-pdf-tests.sh parallel_prepare` runs all five in the selected mode. A second argument can select one case.
- `bash run-pdf-tests.sh v063_shared_render_matches_sequential` checks exact cached PNG bytes against independent rendering. Requires OCR models, but no Ollama or RabbitMQ.
- `cargo test --release --lib v063_` checks cache bounds, order and invalid PDF handling without Ollama.

## Scheduling and diagnostics

TEXT preparation and the CPU OCR/render pipeline run concurrently in parallel mode. Qwen HTTP requests still execute in TEXT, OCR, VISION order. OCR streaming retains at most 16 MiB of compressed PNGs for VISION; no change to rendering scale, page limits or OCR worker count. On cache overflow or OCR failure VISION is prepared independently. Existing timeout behavior remains: blocking native work already in progress cannot be forcibly interrupted by Tokio timeout. Do not run overlapping live test/service requests on this single GPU.

`pdf-test-results.txt` is overwritten per invocation, but a benchmark retains both modes in that file. `[COMBO PREP]`, `[PDF RENDER]`, `[OCR INFERENCE]` (per page, excluding model load and PNG decoding), `[OCR PIPELINE]`, `[OLLAMA DONE]`, `[VISION CACHE]`, `[COMBO REGEX]` and `[TEST TIME]` identify stages. Concurrent stage durations must not be added as total wall time. `[TEST MEMORY]` records peak Rust process resident/working-set memory since process start, not per-case incremental RAM, Ollama or VRAM. Separate test processes are used for each mode. `[BENCHMARK]` compares per-case elapsed time with compilation excluded and marks failed assertions as timing-only. Ollama warm/cold cache state can affect measurements; repeat benchmarks before making throughput claims.


- `bash run-pdf-tests.sh v062_actual_pdf_vat` checks native PDF text and VAT
  for the three fixtures without Ollama or RabbitMQ; run this first.
- `bash run-pdf-tests.sh` runs all five live cases and writes pdf-test-results.txt.

- `cargo test --release --bin ollama-service pdf_live_tests::direct_ -- --nocapture`
  runs two wire-level negative tests; no Ollama or RabbitMQ required.
- `cargo test --release --bin ollama-service live_pdf_ -- --ignored --nocapture --test-threads=1`
  runs five actual PDF/model regressions sequentially.
- `cargo test --release --bin ollama-service live_pdf_etm_two_pages_full -- --ignored --nocapture`
  runs one actual PDF case.

The live tests require running Ollama, the configured text/vision models, and OCR
models. The ordinary service does NOT need to run. Stop its consumer if it could
compete for GPU resources. `.env` must use `OLLAMA_PDF_MODE=combo`. It is read using
exactly the existing service configuration loader; no `.env` changes are made.
No broker connection, Lisp process, database or Bitrix24 request is needed.

## Scope

Both the real RabbitMQ consumer and test call `handle_ai_request`, which decodes
`AiRequest`, invokes `inference` and constructs `AiResponse`. The test serializes
and decodes the response in memory. The test ID stands in for the AMQP correlation
ID. No AMQP delivery metadata, ACK, publisher confirmation or transport is tested.
All real TEXT/OCR/VISION/REGEX work remains in the existing inference function.
`duration_ms` is measured using Rust Instant; `roundtrip_ms` also includes response
serialization/deserialization (request serialization and loading are outside it).

FULL schema and system/user prompt snapshots were extracted from the shipped
v0.6.2 `lisp/test-pdf.lisp`; BASIC snapshots from the shipped `pipeline.lisp` in
sbis-cl-full-pdf-v0.5.6. Unknown metadata hints mirror the standalone Lisp tests.
These are semantically equivalent Protobuf requests constructed by Rust, not a
live execution of the Lisp encoder. Expected invoice values are only assertions.
If the Lisp schema/prompt changes, update the snapshots intentionally.

The test asserts required keys (31 for FULL, 7 for BASIC), mandatory fields, banking data, classification,
COMBO status, all four method results, and page diagnostics. FULL additionally
checks the VAT breakdown, names, buyer bank abstention, addresses, contract,
payment purpose and description; BASIC optional bank fields are checked if non-null, and missing/null optional fields are logged as BASIC COVERAGE rather than contract failures. Cost article/handwriting must not contain non-null values in these
printed invoices. Mismatches are accumulated and reported, not silently repaired.
These are strict regression expectations; they may expose existing bugs. The
three PDFs contain real business data and are ignored by Git locally by default.
The archive is intended for private local testing, not public distribution.

Rust compilation and real inference were not executed in the packaging environment. The shell runner was syntax-checked and tested with mocked Cargo success, failed assertions and zero-test execution. No measured acceleration is claimed.
