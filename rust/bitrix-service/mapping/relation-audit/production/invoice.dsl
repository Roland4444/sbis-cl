; READ ONLY relation audit. Existing registration mapping is not replaced.
(process :invoice
  (target 1084 48 "DT1084_48:NEW" 516)
  (identity "ufCrm26InvoiceNumber" "ufCrm26InvoiceDate" "ufCrm26PayerInn" "ufCrm26RecipientInn")
  (relations
    (relation :contract-link
      (target :contract)
      (match-fields "ufCrm26StatedContractNumber" "ufCrm26StatedContractDate" "ufCrm26PayerInn" "ufCrm26RecipientInn")
      (target-kinds :contract :offer)
      (skip-flag "ufCrm26ContractNotRequired")
      (write-fields "ufCrm26ContractLink" "parentId1078"))))
