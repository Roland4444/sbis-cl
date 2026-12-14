; Test target confirmed by actual items 2 and 4. Never accepted by invoice mapping.
(mapping
  (target 1140 74 "DT1140_74:NEW" 516)
  ("title" (contract-title "[TEST-CONTRACT]"))
  ("ufCrm52ContractNumber" (field "own_number"))
  ("ufCrm52DocDate" (field "own_date"))
  ("ufCrm52Contractsubject" (field "subject"))
  ("ufCrm52Contractamount" (contract-money))
  ("ufCrm52PartyAInn" (field "our_inn"))
  ("ufCrm52PartyAName" (field "our_name"))
  ("ufCrm52PartyBInn" (field "counterparty_inn"))
  ("ufCrm52PartyBName" (field "counterparty_name"))
  ("ufCrm52CounterpartyInn" (field "counterparty_inn"))
  ("ufCrm52CounterpartyName" (field "counterparty_name"))
  ("ufCrm52ValidFrom" (field "valid_from"))
  ("ufCrm52ValidTo" (field "valid_to"))
  ("ufCrm52IdSaby" (field "sbis_document_id"))
  ("ufCrm52LinkSaby" (source-url))
  ("ufCrm52SourceExternalId" (source-id))
  ("ufCrm52DedupKey" (dedup-key))
  ("ufCrm52SourceText" (source-text))
  ("ufCrm52Files" (attachment "file_name" "file_content")))
; No guessed enums or references: ContractKind, DocType, Paymenttype, Project,
; Company, LegalEntity, Counterparty, ParentContract, ApprovalChain and Incoming omitted.
; Base number/date and payment terms retained inside SourceText, not substituted for own_number/date.
