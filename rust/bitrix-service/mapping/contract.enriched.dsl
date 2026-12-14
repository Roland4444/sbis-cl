; Test target confirmed by actual items 2 and 4. Never accepted by invoice mapping.
(mapping
  (target 1140 74 "DT1140_74:NEW" 516)
  ("title" (contract-title "[TEST-CONTRACT]"))
  ("ufCrm52ContractKind" (lookup "document_type" ("contract" 1104) ("supplement" 1106) ("specification" 1112)))
  ("ufCrm52DocType" (lookup "document_type" ("contract" 1152) ("supplement" 1154)))
  ("ufCrm52Source" (lookup "source_system" ("sbis" 1214)))
  ("ufCrm52LegalEntity" (lookup "our_inn"
    ("3000002980" 1174) ; Моздокская
    ("3000013051" 1176) ; Звездная
    ("3000011270" 1180) ; Нахимова
    ("3000011640" 1182) ; Куйбышева
    ("3000013164" 1184) ; Рыбацкая
    ("3000011248" 1186) ; Максакова
    ("3000014640" 1188) ; Тетрис
    ("3000011230" 1190) ; Набережная
    ("3000022730" 1192))) ; Ярославская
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

; Only exact schema enum labels matched to manifest identities.
; Specification has no exact DocType enumeration: retain its distinct ContractKind.
; Project/Department/CRM company bindings/Paymenttype/ParentContract/ApprovalChain
; remain absent until their business rules are verified. No stage transitions.
