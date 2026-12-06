(in-package #:sbis-service)

(defun json-readable-unicode (text)
  (with-output-to-string (out)
    (loop with i = 0
          with len = (length text)
          while (< i len)
          do
             (if (and (char= (char text i) #\\)
                      (< (1+ i) len))
                 (let ((next (char text (1+ i))))
                   (let ((code
                           (when (and (char= next #\u)
                                      (<= (+ i 6) len))
                             (ignore-errors
                               (parse-integer text
                                              :start (+ i 2)
                                              :end (+ i 6)
                                              :radix 16)))))
                     (if (and code
                              (<= #x80 code #xFFFF)
                              (not (<= #xD800 code #xDFFF)))
                         (progn
                           (write-char (code-char code) out)
                           (incf i 6))
                         (progn
                           (write-char (char text i) out)
                           (write-char next out)
                           (incf i 2)))))
                 (progn
                   (write-char (char text i) out)
                   (incf i))))))
(defun pretty-print-json (json-string &key (indent "  "))
  "Format compact JSON like Rust's serde_json::to_string_pretty:
2-space indent, space after ':', newlines around braces/brackets/commas.
Whitespace outside strings is stripped. String literals are untouched."
  (with-output-to-string (out)
    (loop with i = 0
          with len = (length json-string)
          with level = 0
          with in-string = nil
          with escape-next = nil
          while (< i len)
          for ch = (char json-string i)
          do
             (labels ((next-nonspace (from dir)
                        (loop for j = from then (+ j dir)
                              while (<= 0 j (1- len))
                              for c = (char json-string j)
                              unless (member c '(#\Space #\Tab #\Newline #\Return))
                                return c)))
               (cond
                 (in-string
                  (write-char ch out)
                  (cond
                    (escape-next (setf escape-next nil))
                    ((char= ch #\\) (setf escape-next t))
                    ((char= ch #\") (setf in-string nil))))
                 ((char= ch #\")
                  (setf in-string t)
                  (write-char ch out))
                 ((member ch '(#\{ #\[))
                  (write-char ch out)
                  (incf level)
                  (unless (member (next-nonspace (1+ i) +1) '(#\} #\]))
                    (write-char #\Newline out)
                    (dotimes (_ level) (write-string indent out))))
                 ((member ch '(#\} #\]))
                  (decf level)
                  (unless (member (next-nonspace (1- i) -1) '(#\{ #\[))
                    (write-char #\Newline out)
                    (dotimes (_ level) (write-string indent out)))
                  (write-char ch out))
                 ((char= ch #\,)
                  (write-char ch out)
                  (write-char #\Newline out)
                  (dotimes (_ level) (write-string indent out)))
                 ((char= ch #\:)
                  (write-char ch out)
                  (write-char #\Space out))
                 ((member ch '(#\Space #\Tab #\Newline #\Return)))
                 (t (write-char ch out)))
               (incf i)))))   ; ← единственное отличие от сломанной версии


(defun download-sbis-incoming-with-meta (login password date-from date-to directory &key guid)
  "Download ZIPs for all accessible documents in the SBIS Incoming register.
Optional :guid selects one document by its SBIS identifier. NIL exports all.
Writes a JSON manifest next to each ZIP, including existing ZIPs.
Returns (values downloaded skipped failed)."
  (when (and guid (not (and (stringp guid) (plusp (length guid)))))
    (error "GUID must be a non-empty string or NIL"))
  (labels
      ((obj (&rest pairs)
         (let ((h (make-hash-table :test 'equal)))
           (loop for (k v) on pairs by #'cddr do (setf (gethash k h) v))
           h))
       (field (alist key)
         (and (listp alist) (cdr (assoc key alist :test #'string=))))
       (metadata-value (value)
         ;; Convert decoded JSON alists into explicit JSON objects.
         (cond
           ((null value) nil)
           ((and (listp value)
                 (every (lambda (x) (and (consp x) (stringp (car x)))) value))
            (let ((h (make-hash-table :test 'equal)))
              (dolist (entry value h)
                ;; Do not persist temporary download links.
                (unless (search "Ссылка" (car entry) :test #'char-equal)
                  (setf (gethash (car entry) h) (metadata-value (cdr entry)))))))
           ((listp value) (map 'vector #'metadata-value value))
           (t value)))
       (save-manifest (doc path page)
         ;; Whitelist metadata: no signed URLs, credentials or session IDs.
         (let* ((json:*lisp-identifier-name-to-json* #'identity)
                (attachments
                   (map 'vector
                       (lambda (a)
                         (obj "id" (field a "Идентификатор")
                              "name" (field a "Название")
                              "type" (field a "Тип")
                              "subtype" (field a "Подтип")))
                       (field doc "Вложение")))
                (data (obj "document_id" (field doc "Идентификатор")
                           "document_type" (field doc "Тип")
                           "document_name" (field doc "Название")
                           "document_date" (field doc "Дата")
                           "attachments" attachments
                           "request" (obj "method" "СБИС.СписокДокументовПоСобытиям"
                                          "registry" "Входящие"
                                          "date_from" date-from
                                          "date_to" date-to
                                          "page" page
                                          "page_size" 200)
                           "document" (metadata-value doc)))
                (part (make-pathname :type "json.part" :defaults path)))
           (unwind-protect
                (progn
                  (with-open-file (stream part :direction :output
                                               :if-exists :supersede
                                               :if-does-not-exist :create
                                               :external-format :utf-8)
                    ; (write-string (json:encode-json-to-string data) stream)
(write-string
  (pretty-print-json
    (json-readable-unicode
      (json:encode-json-to-string data)))
  stream)
                    (terpri stream))
                  (uiop:rename-file-overwriting-target part path))
             (when (probe-file part) (delete-file part)))))
       (manifest-same-revision-p (path doc)
         (let ((old (jget (json-read (read-text path)) "document")))
           (labels ((fingerprint (d)
                      (list (field d "Идентификатор") (field d "Дата")
                            (field d "Редакция")
                            (mapcar (lambda (a)
                                      (list (field a "Идентификатор") (field a "Название")
                                            (field a "Тип") (field a "Подтип")
                                            (field a "Редакция") (field a "Удален")
                                            (field (field a "Файл") "Хеш")))
                                    (field d "Вложение")))))
             (and old (equal (fingerprint old) (fingerprint doc))))))
       (rpc (url method params &optional sid)
         (let* ((json:*lisp-identifier-name-to-json* #'identity)
                (json:*json-identifier-name-to-lisp* #'identity)
                (json:*identifier-name-to-key* #'identity)
                (json:*json-array-type* 'list)
                (payload (json:encode-json-to-string
                          (obj "jsonrpc" "2.0" "method" method
                               "params" params "id" 1)))
                (headers (append
                          '(("Content-Type" . "application/json; charset=utf-8"))
                          (when sid (list (cons "X-SBISSessionID" sid)))))
                (response (json:decode-json-from-string
                           (dex:post url :headers headers :content payload
                                     :connect-timeout 20 :read-timeout 120)))
                (rpc-error (field response "error")))
           (when rpc-error
             (error "SBIS ~A: ~A" method (field rpc-error "message")))
           (unless (assoc "result" response :test #'string=)
             (error "SBIS ~A: result missing in response" method))
           (field response "result")))
       (safe-id (id)
         (map 'string (lambda (c)
                        (if (or (and (char<= #\a c) (char<= c #\z))
                                (and (char<= #\A c) (char<= c #\Z))
                                (digit-char-p c) (char= c #\-) (char= c #\_))
                            c #\_))
              id))
       (zip-bytes-p (b)
         (and (typep b '(vector (unsigned-byte 8)))
              (>= (length b) 4)
              (= (aref b 0) 80) (= (aref b 1) 75)
              (member (aref b 2) '(3 5 7))
              (member (aref b 3) '(4 6 8))))
       (zip-p (path)
         (and (probe-file path)
              (with-open-file (s path :element-type '(unsigned-byte 8))
                (let ((b (make-array 4 :element-type '(unsigned-byte 8))))
                  (and (= (read-sequence b s) 4)
                       (zip-bytes-p b))))))
       (official-host-p (host)
         ;; Send the SID only to Saby/SBIS hosts, never to third-party redirects.
         (some (lambda (suffix)
                 (let ((n (length host)) (k (length suffix)))
                   (and (>= n k)
                        (string-equal host suffix :start1 (- n k))
                        (or (= n k)
                            (char= (char host (- n k 1)) #\.)))))
               '("saby.ru" "sbis.ru")))
       (host-of (url)
         (or (quri.uri:uri-host (quri:uri url)) "unknown"))
       (http-error-text (body)
         ;; DEX:RESPONSE-BODY may be UTF-8 octets when :FORCE-BINARY T.
         ;; Do not print #(123 34 ...) or expose signed download URLs.
         (typecase body
           (string body)
           ((vector (unsigned-byte 8))
            (handler-case
                (sb-ext:octets-to-string body :external-format :utf-8)
              (error () "Could not decode UTF-8 response")))
           (t "")))
       (archive-not-ready-p (body)
         (let* ((text (http-error-text body))
                ;; Saby returns classid ...1AA0000F1002 while generating
                ;; the final ZIP/PDF.  The exact JSON error.code may be -32800.
                (error-object
                  (ignore-errors
                    (let* ((json:*json-identifier-name-to-lisp* #'identity)
                           (json:*identifier-name-to-key* #'identity))
                      (field (json:decode-json-from-string text) "error"))))
                (message (field error-object "message"))
                (classid (field (field error-object "data") "classid")))
           (or (and (stringp classid)
                    (search "1AA0000F1002" classid :test #'char-equal))
               (search "1AA0000F1002" text :test #'char-equal)
               (and (stringp message)
                    (search "формиру" message :test #'char-equal))
               (and (search "PDF" text :test #'char-equal)
                    (search "формиру" text :test #'char-equal)))))
       (get-zip-following-redirects (initial-url sid)
         ;; Handle redirects without sending X-SBISSessionID to foreign hosts.
         (let ((url initial-url)
               (visited (make-hash-table :test 'equal))
               (cookie-jar (cl-cookie:make-cookie-jar)))
           (loop repeat 12 do
             (when (gethash url visited)
               (error "ZIP redirect loop at host ~A" (host-of url)))
             (setf (gethash url visited) t)
             (let* ((parsed (quri:uri url))
                    (scheme (quri.uri:uri-scheme parsed))
                    (host (host-of url))
                    (headers (when (official-host-p host)
                               (list (cons "X-SBISSessionID" sid)))))
               (unless (string-equal scheme "https")
                 (error "ZIP download refused non-HTTPS redirect to ~A" host))
               (handler-case
                   (multiple-value-bind (bytes status response-headers)
                       (dex:get url :headers headers :cookie-jar cookie-jar
                                :force-binary t :max-redirects 0
                                :connect-timeout 20 :read-timeout 180)
                     (cond
                       ((= status 200)
                        (return-from get-zip-following-redirects bytes))
                       ((member status '(301 302 303 307 308))
                        (let ((location (gethash "location" response-headers)))
                          (unless (and (stringp location) (plusp (length location)))
                            (error "ZIP HTTP ~D from ~A has no Location header"
                                   status host))
                          (setf url
                                (quri:render-uri
                                 (quri:merge-uris (quri:uri location) parsed)))
                          (format t "SBIS ZIP: HTTP ~D redirect ~A -> ~A~%"
                                  status host (host-of url))))
                       (t (error "ZIP download returned HTTP ~D from ~A"
                                 status host))))
                 (dex:http-request-failed (e)
                   ;; HTTP 500 is expected while Saby assembles a PDF/ZIP.
                   ;; Dexador signals this condition rather than returning
                   ;; status 500, so the retry logic must start HERE.
                   (let* ((status (dex:response-status e))
                          (body (dex:response-body e))
                          (message (http-error-text body)))
                     (cond
                       ((and (= status 500) (archive-not-ready-p body))
                        (return-from get-zip-following-redirects :not-ready))
                       ((member status '(429 502 503 504))
                        (return-from get-zip-following-redirects :temporary-error))
                       (t (error "ZIP HTTP ~D from ~A: ~A"
                                 status host
                                 (subseq message 0 (min 350 (length message)))))))))))
           (error "ZIP: too many redirects; last host ~A" (host-of url))))
       (fetch-zip-bytes (url sid)
         ;; Asynchronous Saby archive generation: documented wait 5-10 sec.
         ;; Retry the ORIGINAL URL so that the server can finish preparing it.
         (loop for attempt from 1 to 18 do
           (let ((result (get-zip-following-redirects url sid)))
             (cond
               ((and (not (keywordp result)) (zip-bytes-p result))
                (return-from fetch-zip-bytes result))
               ((or (member result '(:not-ready :temporary-error))
                    (and (not (keywordp result))
                         (archive-not-ready-p result)))
                (if (< attempt 18)
                    (progn
                      (format t "SBIS ZIP: file is being prepared, retry ~D/18 in 5 seconds~%"
                              attempt)
                      (sleep 5))
                    (error "SBIS ZIP was not ready after 18 attempts (about 85 seconds)")))
               (t (error "ZIP response is not an archive (~D bytes): ~A"
                         (length result)
                         (let ((msg (http-error-text result)))
                           (subseq msg 0 (min 250 (length msg))))))))))
       )
    (let* ((out (uiop:ensure-directory-pathname directory))
           (sid (rpc "https://online.sbis.ru/auth/service/"
                     "СБИС.Аутентифицировать"
                     (obj "Параметр" (obj "Логин" login "Пароль" password))))
           (seen (make-hash-table :test #'equal))
           (downloaded 0) (skipped 0) (failed 0) (matched nil))
      (unless (and (stringp sid) (plusp (length sid)))
        (error "SBIS did not return a session ID"))
      (ensure-directories-exist (merge-pathnames "placeholder" out))
      ;; RENAME-FILE merges a relative destination pathname with the source.
      ;; Normalize OUT to an absolute directory first, otherwise ./downloads/
      ;; may become ./downloads/./downloads/ during rename.
      (setf out (truename out))
      (unwind-protect
          (progn
            (loop for page from 0 do
        (let* ((result
                 (rpc "https://online.sbis.ru/service/?srv=1"
                      "СБИС.СписокДокументовПоСобытиям"
                      (obj "Фильтр"
                           (obj "ТипРеестра" "Входящие"
                                "ДатаС" date-from
                                "ДатаПо" date-to
                                "Навигация" (obj "РазмерСтраницы" "200"
                                                 "Страница" (write-to-string page))))
                      sid))
               (entries (field result "Реестр"))
               (documents (mapcar (lambda (entry) (field entry "Документ")) entries))
               (more (field (field result "Навигация") "ЕстьЕще")))
          (format t "SBIS: page ~D, incoming documents ~D~%" page (length documents))
          (dolist (doc (if guid
                           (remove-if-not
                            (lambda (d)
                              (let ((id (field d "Идентификатор")))
                                (and (stringp id) (string-equal id guid))))
                            documents)
                           documents))
            (setf matched t)
(format t "~%ID: ~A~%Тип: ~A~%Название: ~A~%Дата: ~A~%"
        (field doc "Идентификатор")
        (field doc "Тип")
        (field doc "Название")
        (field doc "Дата"))

(dolist (attachment (field doc "Вложение"))
  (format t "  Вложение: ~A | Тип: ~A | Подтип: ~A~%"
          (field attachment "Название")
          (field attachment "Тип")
          (field attachment "Подтип")))



            (let ((id (field doc "Идентификатор"))
                  (url (field doc "СсылкаНаАрхив")))
              (unless (and (stringp id) (gethash id seen))
                (when (stringp id) (setf (gethash id seen) t))
                (if (not (stringp id))
                    (progn (incf failed)
                           (format *error-output* "No document ID~%"))
                    (let* ((name (format nil "document-~A.zip" (safe-id id)))
                           (path (merge-pathnames name out))
                           (manifest (make-pathname :type "json" :defaults path))
                           (part (merge-pathnames (concatenate 'string name ".part") out)))
                      (handler-case
                          (if (zip-p path)
                              (progn
                                (unless (and (probe-file manifest) (manifest-same-revision-p manifest doc))
                                  (error "Existing ZIP has no matching manifest/revision; retain old pair and review"))
                                (incf skipped)
                                (format t "Already present; coherent pair retained: ~A~%" manifest))
                              (progn
                                (unless (and (stringp url) (<= 8 (length url))
                                             (string-equal url "https://" :end1 8))
                                  (error "No usable ZIP link"))
                                (unwind-protect
                                     (progn
                                       ;; Original ZIP fetch and signature checks.
                                       (let ((bytes (fetch-zip-bytes url sid)))
                                         (with-open-file
                                             (stream part :direction :output
                                                          :if-exists :supersede
                                                          :if-does-not-exist :create
                                                          :element-type '(unsigned-byte 8))
                                           (write-sequence bytes stream)))
                                       (unless (zip-p part)
                                         (error "Saved ZIP failed signature check"))
                                       ;; Publish manifest BEFORE the ready ZIP.
                                       (save-manifest doc manifest page)
                                       (when (probe-file path) (delete-file path))
                                       (rename-file part path)
                                       (incf downloaded)
                                       (format t "Saved: ~A~%Manifest: ~A~%" path manifest))
                                  (when (probe-file part) (delete-file part)))))
                        (error (e)
                          (incf failed)
                          (format *error-output* "Failed: ~A (~A)~%" id e))))))))
          (when (and guid matched) (return))
          ;; The events-list API does not always expose ЕстьЕще. Fetch another
          ;; page whenever the current page is full; an empty page ends the list.
          (unless (or (equal more "Да")
                      (and (null more) (= (length entries) 200)))
            (return))
          (when (null entries)
            (error "SBIS claims another page, but page ~D is empty" page))))
      (when (and guid (not matched))
        (format t "GUID not found in requested date range: ~A~%" guid))
      (format t "Done: downloaded ~D, already present ~D, failed ~D~%"
              downloaded skipped failed)
            (values downloaded skipped failed))
        ;; Free the session so repeated exports do not accumulate logins.
        (ignore-errors
          (rpc "https://online.sbis.ru/auth/service/"
               "СБИС.Выход" (obj) sid))))))