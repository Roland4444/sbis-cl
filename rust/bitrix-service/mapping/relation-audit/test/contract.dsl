; READ ONLY relation audit. ContractBasis is not assumed to be a structured base number.
(process :contract
  (target-from "../../contract.dsl")
  (identity "ufCrm52ContractNumber" "ufCrm52DocDate" "ufCrm52PartyAInn" "ufCrm52PartyBInn")
  (kind-field "ufCrm52ContractKind")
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
      (write-fields "ufCrm52ParentContract"))))
