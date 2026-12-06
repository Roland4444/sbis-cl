(defpackage #:sbis-config
  (:use #:cl)
  (:export #:*host* #:*port* #:*vhost* #:*user* #:*password* #:*ca*
           #:*bitrix-requests* #:*bitrix-responses* #:*ai-requests* #:*ai-responses*
           #:*inbox-directory* #:*demo-inbox-directory* #:*spool-directory*
           #:*offline-spool-directory* #:*ollama-model* #:*sbis-profiles*
           #:*download-interval* #:*scan-interval* #:*lookback-days*
           #:*zip-charset* #:*ai-policy* #:*max-archive-bytes* #:*max-file-bytes*))
(defpackage #:sbis-service
  (:use #:cl #:sbis-config)
  (:export #:main #:test-process-guids #:demo-invoice #:test-download-guid
           #:download-sbis-incoming-with-meta #:run-tests #:run-pilot #:retry-job
           #:inspect-job #:scan-once))
(in-package #:sbis-service)
