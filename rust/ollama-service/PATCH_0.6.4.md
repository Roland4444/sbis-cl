# ollama-service v0.6.4 — consolidated candidate

## Installation

Extract this overlay into the existing `sbis-cl/` directory (parent of `rust/` and `lisp/`) with replacement. It is not a standalone repository. Existing `src/lib.rs`, build.rs, proto/service.proto, OCR models and dependencies remain required. Do not replace the real `.env`. No changes to Bitrix, RabbitMQ, production Lisp orchestration or Protobuf schema. The included Lisp test file is the previous v0.6.3 snapshot with an extra offline export helper.

In `rust/ollama-service/.env`, use one occurrence of each setting:

```dotenv
OLLAMA_PDF_MODE=combo
COMBO_EXECUTION_MODE=parallel_prepare
OCR_WORKERS=2
```

Remove any obsolete `OLLAMA_COMBO_PARALLEL` setting: it is not read. Missing COMBO_EXECUTION_MODE defaults to sequential. Keep other settings (model names, model directory, AMQP URL) unchanged. On the Ollama server use one concurrent request and one loaded model initially (separate server configuration). No overlapping Qwen HTTP requests are added.

## Commands (Git Bash from rust/ollama-service)

```bash
bash run-pdf-test.sh --offline
bash run-pdf-test.sh v062_actual_pdf_vat
bash run-pdf-test.sh --unit
bash run-pdf-test.sh benchmark live_pdf_etm_two_pages_full
bash run-pdf-test.sh parallel_prepare
bash run-pdf-test.sh sequential
bash run-pdf-test.sh benchmark
bash run-pdf-test.sh --file tests/fixtures/pdf_live/file-129640.pdf full
bash run-pdf-test.sh --file tests/fixtures/pdf_live/file-129640.pdf basic
```

`--offline`: one Rust test with five cases (15 actual model JSON outputs from v0.6.1). Re-extract native text from the original PDFs and recompute REGEX and COMBO. No Ollama, OCR inference, AMQP or `.env` needed at runtime; building still requires the Rust dependencies. `--unit` includes library and binary nonignored tests; it does not run live Ollama tests. The original ignored render equivalence test remains available as `bash run-pdf-test.sh v063_shared_render_matches_sequential` (requires OCR models). The previous plural script name remains an alias.

### Exact Lisp wire test

From `lisp/` under WSL:

```bash
./run.sh --load test-pdf.lisp --eval '(sbis-service::export-pdf-test-request "file-129640.pdf" "direct-nf299.pb" :profile :full)'
```

From `rust/ollama-service/` in Git Bash:

```bash
bash run-pdf-test.sh --request ../../lisp/direct-nf299.pb
```

This uses the original encoded AiRequest, no broker; handler returns AiResponse and test decodes its serialized bytes. Probe modes check transport/JSON, not ground-truth recognition accuracy. Inspect `_combo.decision` and `_combo.unresolved` for manual review. Five known PDF/profile regressions apply field assertions.

## Changes and preserved behavior

- Base: the uploaded v0.6.3-parallel-prepare archive. Preserve local_ocr.rs and pdf_input.rs byte for byte, including bounded 16 MiB PNG cache, shared render, streaming OCR, fallback rendering and cache tests. CPU native extraction/render/OCR overlap with the first Qwen request; subsequent Qwen OCR and VISION calls remain serial. GPU concurrency, AMQP prefetch, timeouts and deployment unchanged.
- Preserve v0.6.2 `verified_table_vat`: explicit table rates, per-row tax arithmetic, all percentages accounted for, totals reconciliation. Preserve `_combo.classification` and manual-review gate. Do not import the weaker VAT or role-anchor changes from the other patch. Retain prior wrapped-product parser and add Cyrillic unit-marker support and regression. Add narrow payment-recipient header fallback with checksum validation for separated bank cells.
- Both profiles extract richer deterministic candidates but retain only fields requested by the caller. BASIC keeps the original seven-required-key contract; missing/null optional fields are a coverage issue, not a failed assertion. Known non-null optional bank values still checked. FULL expects 31 keys. No forced null insertion into sparse BASIC output, no expected answers in prompts. Preserve original voting/role anchor behavior.
- Common production handler reused by direct tests. Offline regression recalculates deterministic output using the same requested-field projection and existing merge. Stored old model responses are not new model results.
- Cargo.toml and lockfile identify v0.6.4; no new dependencies. `.env.example` is an example, not production credentials.

## Output

`pdf-test-results.txt` is overwritten for each invocation (benchmark includes both modes). JSON AiResponse files go to `pdf-test-output/result-<mode>-<id>.json`, separating the two benchmark runs. Live report includes per-branch preparation/model/total timings and peak Rust process RSS, not Ollama RAM or GPU VRAM. RSS is process-lifetime peak, not isolated per document. Benchmark is sequential-first, parallel-second; model load/warm-up and OS cache can affect comparisons. Run multiple passes for reliable measurements. Reports contain invoice data; handle them as confidential.

## Verification status

Archive and script syntax checked; mock Cargo tests checked mode switching, comparison, failure propagation, zero-test detection, offline and file/request argument handling. All 15 saved model responses compared with actual uploaded v0.6.1 log. No Rust toolchain, SBCL or local Ollama available here: no Rust compilation, Lisp export execution, offline regression or live GPU benchmark was performed. Candidate, not a confirmed passing release.
