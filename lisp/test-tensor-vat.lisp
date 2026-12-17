(in-package #:sbis-service)

(defun test-tensor-vat ()
  "Offline regression: real parse-invoice-xml, no network/CRM/spool writes."
  (let ((count 0))
    (flet ((check (expected rows)
             (let ((xml (format nil "<Файл Формат='ЭДОСч' ВерсияФормата='3.01'><Документ Номер='1' Дата='25.11.2026'><Валюта КодОКВ='643'/><ТаблДок>~A<ИтогТабл Сумма='100.00'/></ТаблДок></Документ></Файл>" rows)))
               (multiple-value-bind (fields format) (parse-invoice-xml (utf8 xml))
                 (assert (equal "tensor301" format))
                 (assert (equal expected (jget fields "vat_code")) ()
                         "Expected VAT ~S, got ~S for ~A" expected (jget fields "vat_code") rows)
                 (assert (= 10000 (jget fields "amount_kopecks")))
                 (if expected
                     (assert (eq fields (invoice-vat-required fields)))
                     (assert (handler-case (progn (invoice-vat-required fields) nil)
                               (error () t))))
                 (incf count)))))
      ;; All supported rates, with explicit percentage type.
      (dolist (rate '("0" "5" "7" "10" "20" "22"))
        (check (concatenate 'string rate "%")
               (format nil "<СтрТабл><НДС Ставка='~A' ТипСтавки='процент'/></СтрТабл>" rate)))
      (check "exempt" "<СтрТабл><НДС Сумма='0.00' Ставка='без НДС' ТипСтавки='текст'/></СтрТабл>")
      (check "5%" "<СтрТабл><НДС Ставка='5' ТипСтавки='процент'/></СтрТабл><СтрТабл><НДС Ставка='5%' ТипСтавки='процент'/></СтрТабл>")
      (check "5%" "<СтрТабл><НДС Ставка='5'/></СтрТабл>")
      ;; Compatibility: existing flat schema, matching aliases, amount-only node.
      (check "22%" "<СтрТабл СтавкаНДС='22%'/><СтрТабл НалСт='22'/>")
      (check "5%" "<СтрТабл СтавкаНДС='5'><НДС Ставка='5%' ТипСтавки='процент'/></СтрТабл>")
      (check "5%" "<СтрТабл НалСт='5'><НДС Сумма='10.00'/></СтрТабл>")
      ;; Missing, conflicting, mixed, repeated and unsupported rates stay in review.
      (check nil "")
      (check nil "<СтрТабл/>")
      (check nil "<СтрТабл><НДС Сумма='0.00'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка=''/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='18' ТипСтавки='процент'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='без НДС' ТипСтавки='процент'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5' ТипСтавки='текст'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5' ТипСтавки='unknown'/></СтрТабл>")
      (check nil "<СтрТабл НалСт='5'><НДС ТипСтавки='процент'/></СтрТабл>")
      (check nil "<СтрТабл НалСт='5'><НДС Ставка='22'/></СтрТабл>")
      (check nil "<СтрТабл СтавкаНДС='0'><НДС Ставка='без НДС'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5'/><НДС Ставка='5'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5'/><НДС Ставка='22'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5'/></СтрТабл><СтрТабл/>")
      (check nil "<СтрТабл><НДС Ставка='0'/></СтрТабл><СтрТабл><НДС Ставка='без НДС'/></СтрТабл>")
      (check nil "<СтрТабл><НДС Ставка='5'/></СтрТабл><СтрТабл><НДС Ставка='22'/></СтрТабл>"))
    (multiple-value-bind (fields format)
        (parse-invoice-xml (utf8 "<Файл><Документ КНД='1115131'/></Файл>"))
      (assert (and (null fields) (null format)))
      (incf count))
    (format t "~&[TENSOR VAT SYNTHETIC] PASS ~D cases~%" count)
    count))

(defun test-tensor-vat-week48
    (&optional (root "range-three-day/2026-11-23--2026-11-29/"))
  "Parse the six already downloaded source XML attachments, without writing or replaying jobs."
  (let ((dir (absolute-directory root))
        (count 0))
    (dolist (case
             '(("2026-11-25/resvnedr2/document-f3333f7a-779d-4c60-a9ae-f6c5b1f7c8e2.zip"
                "ON_SCHET___20261125_98941eb9-d393-44b7-a13e-0c3a58abd1e9.xml" "7579" "5%" 300000)
               ("2026-11-25/resvnedr1/document-98d86aa0-7c0e-4b44-bf5c-7978dfce30f1.zip"
                "ON_SCHET___20261125_8531b8c6-99c3-4164-b4e5-8ac516ea9105.xml" "7487" "5%" 600000)
               ("2026-11-25/resvnedr1/document-58eb3f18-8d91-4ba3-a4d7-871ca9655614.zip"
                "ON_SCHET___20261125_c5cbbbe2-bf2f-40f7-9d06-badeb2893f39.xml" "2843" "exempt" 480000)
               ("2026-11-26/resvnedr/document-a29e1835-f06d-48a6-aabc-cc59c92ba1eb.zip"
                "ON_SCHET___20261126_52efab46-3d7f-4635-bc09-1e60de330e73.xml" "17271" "5%" 11073500)
               ("2026-11-27/resvnedr2/document-e34ed1e2-fedd-4060-9e32-e9bc7311223e.zip"
                "ON_SCHET___20261127_752e766c-90da-463b-9ea0-f30892f3f4a8.xml" "СТ-69" "exempt" 28000000)
               ("2026-11-27/resvnedr/document-c904446d-477f-41ed-90bb-a8a63c8752d3.zip"
                "ON_SCHET___20261127_eddb06a2-d4e3-4b75-81b4-8107ba232f9e.xml" "СТ-65" "exempt" 7500000)))
      (destructuring-bind (relative name number expected amount) case
        (let* ((path (merge-pathnames relative dir))
               (members (read-sbis-zip path))
               (member (find name members :key #'zip-member-name :test #'equal)))
          (unless (and member (zip-member-bytes member))
            (error "Original XML not found: ~A in ~A" name path))
          (multiple-value-bind (fields format) (parse-invoice-xml (zip-member-bytes member))
            (assert (equal "tensor301" format))
            (assert (equal number (jget fields "invoice_number")))
            (assert (equal expected (jget fields "vat_code")) ()
                    "Invoice ~A: expected ~A, got ~A" number expected (jget fields "vat_code"))
            (assert (eql amount (jget fields "amount_kopecks")))
            (invoice-vat-required fields)
            (incf count)
            (format t "~&[TENSOR VAT] invoice=~A vat=~A amount_kopecks=~D PASS~%"
                    number expected amount)))))
    (format t "~&[TENSOR VAT WEEK48] PASS ~D/6~%" count)
    count))
