(defpackage #:sbis-config
  (:use #:cl)
  (:export #:*amqp-url*
           #:*bitrix-requests* #:*bitrix-responses* #:*ai-requests* #:*ai-responses*
           #:*inbox-directory* #:*demo-inbox-directory* #:*spool-directory*
           #:*offline-spool-directory* #:*sbis-profiles*
           #:*download-interval* #:*realtime-poll-interval* #:*scan-interval* #:*lookback-days*
           #:*ai-policy* #:*max-archive-bytes* #:*max-file-bytes*))
(defpackage #:sbis-service
  (:use #:cl #:sbis-config)
  (:export #:main #:test-create-from-range #:test-range-runner #:test-process-guids #:demo-invoice #:test-download-guid
           #:download-sbis-incoming-with-meta #:run-tests #:run-pilot #:retry-job
           #:test-xml-parser #:test-xml-reference #:inspect-job #:scan-once #:test-rabbit #:unzip-all #:unzip-cp866))
(in-package #:sbis-service)
