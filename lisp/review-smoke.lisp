(dolist (f '("dependencies" "package" "config" "protobuf"
             "common" "downloader-meta" "extractor" "xml"
             "invoice-xml" "pipeline" "profiles" "amqp"
             "main" "tests"))
  (load (concatenate 'string f ".lisp")))

(in-package #:sbis-service)

(defparameter *smoke-root* #P"spool-review-smoke/")
(defparameter *smoke-req* "relits.test1134.review.requests")
(defparameter *smoke-res* "relits.test1134.review.responses.sbis")

(defun smoke-path (name)
  (merge-pathnames name *smoke-root*))

(defun smoke-save (path bytes)
  (if (probe-file path)
      (unless (equalp (read-octets path) bytes)
        (error "Payload conflict: ~A" path))
      (durable-write path bytes)))

(defun smoke-pdf (path lines)
  (let* ((body
           (with-output-to-string (s)
             (format s "BT /F1 14 Tf 50 780 Td~%")
             (dolist (line lines)
               (format s "(~A) Tj 0 -24 Td~%" line))
             (format s "ET~%")))
         (objs
           (list
            "<< /Type /Catalog /Pages 2 0 R >>"
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"
            (format nil "<< /Length ~D >>~%stream~%~Aendstream"
                    (length body) body)))
         (out (format nil "%PDF-1.4~%"))
         (offsets nil))
    (loop for obj in objs for n from 1 do
      (push (length out) offsets)
      (setf out
            (concatenate 'string out
                         (format nil "~D 0 obj~%~A~%endobj~%" n obj))))
    (let ((xref (length out)))
      (setf out
            (concatenate
             'string out
             (with-output-to-string (s)
               (format s "xref~%0 6~%0000000000 65535 f ~%")
               (dolist (off (reverse offsets))
                 (format s "~10,'0D 00000 n ~%" off))
               (format s "trailer~%<< /Size 6 /Root 1 0 R >>~%startxref~%~D~%%%EOF~%"
                       xref)))))
    (smoke-save path (utf8 out))))

(defun smoke-stage (job kind file fields reason)
  (let* ((id (format nil "~A--review-1" job))
         (bytes (read-octets file))
         (p (octets)))
    (pb-string p 1 id)
    (pb-string p 2 job)
    (pb-string p 3 kind)
    (pb-int p 4 336)
    (pb-string p 5 (file-namestring file))
    (pb-bytes p 6 bytes)
    (pb-string p 7 (sha256 bytes))
    (pb-string p 8 (json-write fields))
    (pb-string p 9 reason)
    (pb-int p 10 1)
    (smoke-save
     (smoke-path (format nil "requests/~A.pb" id)) p)
    (format t "~&[STAGED] ~A~%" id)))

(defun smoke-prepare ()
  (let ((inv (smoke-path "demo-invoice.pdf"))
        (con (smoke-path "demo-contract.pdf")))

    (smoke-pdf inv
      '("TEST ONLY - NOT FOR PAYMENT"
        "Invoice DEMO-1 / 2026-12-14"
        "Amount: RUB 100.00"
        "Supplier INN: 3015115916"
        "Payer INN: 3000011270"
        "Bank: VTB"
        "BIK: 044525411"
        "Account: 40702810606470000072"
        "Correspondent: 30101810145250000411"))

    (smoke-pdf con
      '("TEST ONLY - NOT A LEGAL CONTRACT"
        "Contract DEMO-2 / 2026-12-14"
        "Our company: Test company"
        "Our INN: 3000011270"
        "Counterparty: Test supplier"
        "Counterparty INN: 3015115916"
        "Subject: Test framework contract"
        "No fixed amount or end date"))

    (smoke-stage
     "review-smoke-invoice" "invoice" inv
     (json-object
      "document_type" "invoice"
      "invoice_number" "DEMO-1"
      "invoice_date" "2026-12-14"
      "amount_kopecks" 10000
      "currency" "RUB"
      "supplier_inn" "3015115916"
      "payer_inn" "3000011270"
      "supplier_bik" "044525411"
      "supplier_account" "40702810606470000072"
      "supplier_corr_account" "30101810145250000411")
     "ТЕСТ. Заполнить название банка по PDF. Не для оплаты.")

    (smoke-stage
     "review-smoke-contract" "contract" con
     (json-object
      "document_type" "contract"
      "own_number" "DEMO-2"
      "own_date" "2026-12-14"
      "our_inn" "3000011270"
      "our_name" "Тестовая организация"
      "counterparty_name" "Тестовый контрагент"
      "subject" "Тестовый рамочный договор")
     "ТЕСТ. Заполнить ИНН контрагента по PDF.")))

(defun smoke-receive (m)
  (let* ((id (cl-bunny:message-correlation-id m))
         (b (cl-bunny:message-body m))
         (p (and (safe-id-p id)
                 (smoke-path
                  (format nil "requests/~A.pb" id)))))

    (unless (and p (probe-file p))
      (cl-bunny:message.nack m :requeue t)
      (error "Foreign response; test stopped"))

    (let* ((r (decode-flat (read-octets p)))
           (f (decode-flat b))
           (kind (text-field f 3))
           (event (text-field f 2))
           (review (text-field f 4))
           (hash (text-field r 7)))

      (unless
          (and
           (equal (cl-bunny:message-content-type m)
                  "application/x-protobuf")
           (equal (cl-bunny:message-type m) "ReviewEvent")
           (equal id (text-field f 1))
           (equal (text-field r 2) (text-field f 5))
           (eql (cdr (assoc 10 r)) (cdr (assoc 6 f)))
           (equal hash (text-field f 7))
           (equal (text-field r 3) (text-field f 8))
           (guid-p review)
           (member kind '("REGISTERED" "DECISION") :test #'equal)
           (equal event
                  (format nil "~A--~A" id (string-downcase kind)))
           (or (equal kind "REGISTERED")
               (and
                (eql (cdr (assoc 4 r)) (cdr (assoc 9 f)))
                (equal (text-field f 13) "CONFIRMED")
                (nonblank (text-field f 10))
                (nonblank (text-field f 11)))))
        (cl-bunny:message.nack m :requeue nil)
        (error "Invalid test event"))

      (smoke-save
       (smoke-path (format nil "events/~A.pb" event)) b)

      (when (equal kind "DECISION")
        (smoke-save
         (smoke-path (format nil "decisions/~A.json" id))
         (utf8 (text-field f 10))))

      (let ((receipt (octets)))
        (pb-string receipt 1 id)
        (pb-string receipt 2 event)
        (pb-string receipt 3 review)
        (pb-string receipt 4 hash)
        (smoke-save
         (smoke-path (format nil "receipts/~A.pb" event))
         receipt))

      (cl-bunny:message.ack m)
      (format t "~&[~A] ~A~%" kind id)

      (when (equal kind "REGISTERED")
        (format t "~A~%" (text-field f 12))))))

(defun smoke-send (folder typ)
  (dolist (p (directory
              (smoke-path (format nil "~A/*.pb" folder))))
    (let* ((b (read-octets p))
           (key (pathname-name p))
           (id (text-field (decode-flat b) 1))
           (marker
             (smoke-path (format nil "sent/~A-~A.ok" typ key))))
      (unless (probe-file marker)
        (confirmed-publish
         *smoke-req* *smoke-res* typ id b)
        (smoke-save marker (utf8 "confirmed"))
        (format t "~&[SENT ~A] ~A~%" typ key)))))

(defun smoke-run ()
  (smoke-prepare)
  (loop
    (with-rabbit ()
      (cl-bunny:queue.declare :name *smoke-req* :passive t)
      (cl-bunny:queue.declare :name *smoke-res* :passive t)
      (cl-bunny:channel.confirm)
      (smoke-send "requests" "ReviewRequest")
      (smoke-send "receipts" "ReviewReceipt"))

    (when
        (every
         (lambda (k)
           (probe-file
            (smoke-path
             (format nil
                     "sent/ReviewReceipt-review-smoke-~A--review-1--decision.ok"
                     k))))
         '("invoice" "contract"))
      (format t "~&[PASS] Both decisions stored and receipts published. No CRM.~%")
      (return))

    (with-rabbit ()
      (let ((q (cl-bunny:queue.declare
                :name *smoke-res* :passive t)))
        (cl-bunny:qos :prefetch-count 1)
        (cl-bunny:subscribe q #'smoke-receive
                            :type :sync :no-ack nil)
        (cl-bunny:consume :one-shot t :timeout 1)))
    (sleep 2)))

(smoke-run)
