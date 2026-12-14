# RelationResolver v0.1 — READ ONLY

This diagnostic binary is additive. Unpack at the project root (the directory containing `rust/`). No existing source, `.env`, Cargo manifest, database, queue or registration mapping is replaced.

## Layout

- `src/bin/relation-resolver.rs` — command line and snapshot/report orchestration.
- `src/relation_audit/{model,schema,resolver,rest}.rs` — data-only DSL registry, schema validator, pure indexed matching, read-only REST.
- `mapping/relation-audit/{test,production}/{invoice,contract}.dsl` — diagnostic process definitions. The test target is imported from the existing registration DSL via `target-from`; field roles and relations are explicit. The production definitions are for audit only.

The existing registration DSL parsers reject new forms. These separate diagnostic profiles are an incremental compatibility measure, not a third central configuration file. A later release will merge the semantic model into the registration parsers after regression testing. The production guard of the existing writer remains untouched.

## Run (from rust/bitrix-service, PowerShell)

```powershell
cargo test --release --bin relation-resolver -- --nocapture
cargo run --release --bin relation-resolver -- --dsl-dir mapping/relation-audit/production --schema contract-resolver-schema.json --check
cargo run --release --bin relation-resolver -- --dsl-dir mapping/relation-audit/test --schema contract-resolver-schema.json --check
```

The test check must fail with the submitted schema: `ufCrm50ContractLink` permits DYNAMIC_1078 instead of DYNAMIC_1140, and `parentId1140` is absent. Fix CRM configuration first, refresh metadata, or explicitly configure a different verified field; do not make test links to production. Production check is expected to pass.

```powershell
cargo run --release --bin relation-resolver -- --dsl-dir mapping/relation-audit/production --live --probe :invoice :contract-link "0202-26" "2026-02-02" "3000013051" "2311340074" --probe :invoice :contract-link "18/11" "2025-11-18" "3000011640" "301808494953" --out relation-resolver-live-report.json 2>&1 | Tee-Object -FilePath relation-resolver-live-results.txt
```

Expected on an unchanged dataset: probes 2422, 1682. Results can change as new CRM items arrive. `before_rejected_source_filter` is the comparable pre-skip count (not a promise of identity with legacy enum or boolean handling). `status_counts` skips source stage `:FAIL`. Existing links are only audited. `--out` requires a new path; old reports are never overwritten.

Offline audit: use `--schema <metadata JSON>` instead of `--live`, and `--dump :contract <contracts JSON> --dump :invoice <invoices JSON>` with the same profile. Metadata must be the full `[{entityTypeId,fields},...]` array. UTF-8 BOM accepted. All CRM rows must belong to the configured stage/category and have all selected fields. Dump is an array, not a REST envelope.

## Grammar (v0.1)

```
(process :name
  (target entity category "stage" assignee) ; or (target-from "relative-mapping.dsl")
  (identity "number" "date" "party-a-inn" "party-b-inn")
  (kind-field "enum-field") ; optional; must pair with document-kinds
  (document-kinds (:semantic "CRM label") ...)
  (relations
    (relation :name
      (target :other-process)
      (match-fields "reference-number" "reference-date" "party-a-inn" "party-b-inn")
      ; OR (existing-only) — no inference of reference number from unrelated CRM text
      (when-kinds :kind ...) ; optional
      (target-kinds :kind ...) ; required for typed targets
      (skip-flag "boolean-field") ; optional
      (write-fields "link-field" ...))))
```

Registry loads `.dsl` files in the chosen directory. Duplicate names/targets, unknown operators, unknown symbolic targets and unknown kinds fail closed. Schema requires scalar fields, supported types, writable link fields, correct target type, exact resolved enum labels. `write-fields` is a declaration of intended relation endpoints only; this version has no REST mutation code. Link audit accepts numeric values already used by the portal and marks unfamiliar encodings invalid, rather than guessing. Number normalization preserves separators. Date exact if supplied, both INNs required. Unknown or incomplete candidate blocks automatic selection. Rejected source/target excluded. No fuzzy matching or latest-candidate selection.

Contract child relation is `existing-only`: current CRM cards do not have a verified separate base number/date pair. `ContractBasis` text is not interpreted as a number. Existing links can be audited for matching parties but not proven against the reference. Future registration integration should use the existing `base_number`/`base_date` Protobuf values and persist pending relations. Test contract kind field has not yet been populated by the existing registration mapping; no kind is inferred from title.

## Limits and next step

No writes, no pending database table, no event handlers, no changes to Protobuf/Lisp/AMQP, no registration support for acts. An act profile can be added declaratively to audit existing cards if its fields, matching operators and CRM link targets meet the same grammar. Recognition/registration is a separate task. Schema validation checks metadata, not actual write permissions or REST write encoding. The snapshot is paginated, not transactional. The test and production profiles both read only. For later writes enforce environment/allowlist independent of DSL, verify link encoding, re-read before mutation and after, preserve existing conflicting links. No production writes permitted.
