; READ ONLY relation audit. ContractBasis is not assumed to be a structured base number.
(process :contract
  (target 1078 38 "DT1078_38:NEW" 516)
  (identity "ufCrm24ContractNumber" "ufCrm24DocDate" "ufCrm24PartyAInn" "ufCrm24PartyBInn")
  (kind-field "ufCrm24ContractKind")
  (document-kinds
    (:contract "Договор")
    (:offer "Договор-оферта")
    (:supplement "Дополнительное соглашение")
    (:annex "Приложение к договору")
    (:specification "Спецификация")
    (:protocol "Протокол разногласий")
    (:order "Заказ к договору"))
  (relations
    (relation :parent-contract
      (target :contract)
      (when-kinds :supplement :annex :specification :protocol :order)
      (target-kinds :contract :offer)
      (existing-only)
      (write-fields "ufCrm24ParentContract"))))
