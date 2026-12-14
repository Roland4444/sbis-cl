; READ ONLY relation audit. Existing registration mapping is not replaced.
(process :invoice
  (target-from "../../invoice.dsl")
  (identity "ufCrm50InvoiceNumber" "ufCrm50InvoiceDate" "ufCrm50PayerInn" "ufCrm50RecipientInn")
  (relations
    (relation :contract-link
      (target :contract)
      (match-fields "ufCrm50StatedContractNumber" "ufCrm50StatedContractDate" "ufCrm50PayerInn" "ufCrm50RecipientInn")
      (target-kinds :contract :offer)
      (skip-flag "ufCrm50ContractNotRequired")
      (write-fields "ufCrm50ContractLink" "parentId1140"))))
