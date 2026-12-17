(in-package #:sbis-service)
(defun test-invoice-excel-offline ()
  "Real SBIS archive/Calc/Protobuf test. Isolated spool, no RabbitMQ or CRM."
  (let* ((started (get-internal-real-time))
         (root (absolute-directory "tests/fixtures/excel_native/"))
         (*spool-directory* (format nil "spool-excel-local-~D-~D-~D/" (get-universal-time) (sb-posix:getpid) started))
         (cases '(("cb88350e-dd00-4ba1-925a-587e9aa8b9bf" "xls" "00316-Декабрь/26" "2026-12-07" 893617 "301600044049" "3000011640" "40802810326390000672" "046015207" "30101810500000000207")
                  ("6b235825-c5b2-4eb3-96f4-ca96db9e9ee9" "xlsx" "78" "2026-12-10" 5500000 "3016046133" "3000011640" "40702810430000079711" "040349602" "30101810100000000602")
                  ("4fa91348-6a3d-4fd5-8dbe-50e805f82ffa" nil)))
         (results nil))
    (dolist (case cases)
      (destructuring-bind (guid ext &optional number date amount supplier payer account bik corr) case
        (let* ((begin (get-internal-real-time))
               (manifest-path (merge-pathnames (format nil "document-~A.json" guid) root))
               (archive (make-pathname :type "zip" :defaults manifest-path))
               (manifest (json-read (read-text manifest-path)))
               (profile (if (equal guid "4fa91348-6a3d-4fd5-8dbe-50e805f82ffa") "resvnedr" "resvnedr2"))
               (jobs (archive-job profile archive manifest)))
          (assert (= (length jobs) (if ext 1 0)))
          (when ext
            (let* ((id (first jobs)) (meta (json-read (read-text (job-path id "metadata.json"))))
                   (text (read-text (job-path id "excel-text.txt")))
                   (req (decode-flat (read-octets (request-path id (request-id-for id "ai" 1) "ai"))))
                   (fields (json-object "document_type" "invoice" "invoice_number" number "invoice_date" date
                                        "amount_kopecks" amount "supplier_inn" supplier "payer_inn" payer
                                        "currency" "RUB" "supplier_account" account "supplier_bik" bik "supplier_corr_account" corr))
                   (original (read-octets (invoice-job-file id meta))))
              (assert (equal (status-of id) "WAITING_AI"))
              (assert (equal (text-field req 10) "text/plain"))
              (assert (equal (text-field req 9) text))
              (assert (not (assoc 8 req)))
              (assert (not (probe-file (job-path id "original.pdf"))))
              (assert (every (lambda (needle) (search needle text)) (list supplier payer account bik corr)))
              ;; Verify original XLS/XLSX is in InvoiceCreate, not PDF. No queueing this request.
              (let* ((validated (validate-invoice-fields fields meta))
                     (encoded (decode-flat (encode-invoice meta validated original "ai"))))
                (assert (equal (text-field encoded 32) (invoice-excel-mime ext)))
                (assert (equalp (cdr (assoc 33 encoded)) original))
                (assert (equal (text-field encoded 5) (sha256 original))))
              ;; Exercise the actual production queue-invoice path in this isolated spool.
              ;; Controlled fixture fields, no Ollama/RabbitMQ/CRM; queue writes local outbox only.
              (setf (gethash "amount_rub" fields) (format nil "~D.~2,'0D" (floor amount 100) (mod amount 100))
                    (gethash "supplier_bank" fields) (if (equal ext "xls") "ФИЛИАЛ \"РОСТОВСКИЙ\" АО \"АЛЬФА-БАНК\"" "КРАСНОДАРСКОЕ ОТДЕЛЕНИЕ N8619 ПАО СБЕРБАНК г. Краснодар")
                    (gethash "_combo" fields) (json-object "bank_recovery" (json-object "status" "verified")))
              ;; Synthetic VAT code used only to exercise the local wire/queue fixture.
              ;; This is not a statement about the original document's tax rate.
              (setf (gethash "vat_rate" fields) "22%" (gethash "vat_status" fields) "taxable")
              (queue-invoice id meta fields "ai" 1)
              (assert (equal (status-of id) "WAITING_BITRIX"))
              (let* ((body (read-octets (request-path id (request-id-for id "invoice" 1) "invoice")))
                     (encoded (decode-flat body)))
                (durable-write (spool-path (format nil "wire/~A.invoice" ext)) body)
                (assert (equal (text-field encoded 32) (invoice-excel-mime ext)))
                (assert (equal (text-field encoded 17) (jget fields "supplier_bank")))
                (assert (equal (text-field encoded 37) "22%"))
                (assert (equal (cdr (assoc 21 encoded)) amount))
                (assert (equalp (cdr (assoc 33 encoded)) original))
                (assert (equal (text-field encoded 5) (sha256 original))))))
          (assert (equal jobs (archive-job profile archive manifest)))
          (push (json-object "guid" guid "format" ext "jobs" (length jobs) "ok" t
                             "elapsed_ms" (round (* 1000 (- (get-internal-real-time) begin)) internal-time-units-per-second)) results))))
    (write-json "excel-native-lisp-results.json"
                (json-object "passed" (length results) "total" (length cases) "spool" *spool-directory*
                             "wire_dir" (namestring (spool-path "wire/"))
                             "elapsed_ms" (round (* 1000 (- (get-internal-real-time) started)) internal-time-units-per-second)
                             "results" (coerce (nreverse results) 'vector)))
    (format t "~&[EXCEL OFFLINE] PASS: 2 invoice jobs; 3 Excel acts excluded; original files + protobuf verified; no CRM~%") t))
