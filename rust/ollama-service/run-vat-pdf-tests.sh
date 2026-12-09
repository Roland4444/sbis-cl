#!/usr/bin/env bash
# Run from rust/ollama-service. No RabbitMQ or CRM connection.
set -euo pipefail
[[ -f Cargo.toml && -f src/pdf_live_tests.rs ]] || { echo 'Run from rust/ollama-service' >&2; exit 2; }
for f in file-128616.pdf file-129640.pdf; do
  [[ -f "tests/fixtures/pdf_live/$f" ]] || { echo "Missing fixture $f" >&2; exit 2; }
done
{ time cargo test --release --bin ollama-service live_vat_ -- --ignored --nocapture --test-threads=1; } 2>&1 | tee vat-pdf-test-results.txt
