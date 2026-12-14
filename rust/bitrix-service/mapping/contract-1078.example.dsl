; EXAMPLE ONLY. Stage placeholder must be replaced with actual verified stage from --contract-inspect-schema.
; All listed ufCrm24 keys occur in chain_1078.json. REST types and enum IDs must be checked.
; Production writes require explicit independent permission.
(mapping
  (target 1078 38 "DT1078_38:VERIFY_STAGE" 516)
  ("title" (contract-title ""))
  ("ufCrm24ContractNumber" (field "own_number"))
  ("ufCrm24DocDate" (field "own_date"))
  ("ufCrm24Contractsubject" (field "subject"))
  ("ufCrm24Contractamount" (contract-money))
  ("ufCrm24PartyAInn" (field "our_inn"))
  ("ufCrm24PartyAName" (field "our_name"))
  ("ufCrm24PartyBInn" (field "counterparty_inn"))
  ("ufCrm24PartyBName" (field "counterparty_name"))
  ("ufCrm24CounterpartyInn" (field "counterparty_inn"))
  ("ufCrm24CounterpartyName" (field "counterparty_name"))
  ("ufCrm24ValidFrom" (field "valid_from"))
  ("ufCrm24ValidTo" (field "valid_to"))
  ("ufCrm24IdSaby" (field "sbis_document_id"))
  ("ufCrm24LinkSaby" (source-url))
  ("ufCrm24SourceExternalId" (source-id))
  ("ufCrm24DedupKey" (dedup-key))
  ("ufCrm24SourceText" (source-text))
  ("ufCrm24Files" (attachment "file_name" "file_content")))
; No guessed enums or references: ContractKind, DocType, Paymenttype, Project,
; Company, LegalEntity, Counterparty, ParentContract, ApprovalChain and Incoming omitted.
; Base number/date and payment terms retained inside SourceText, not substituted for own_number/date.
