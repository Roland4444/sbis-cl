(in-package #:sbis-config)
(defparameter *amqp-url*
  "amqps://sbis-test-user:RABBIT_PASSWORD@romach.space:5671/sbis-test")
(defparameter *ca* "/etc/ssl/certs/ca-certificates.crt")
(defparameter *bitrix-requests* "relits.test1134.bitrix.requests")
(defparameter *bitrix-responses* "relits.test1134.bitrix.responses.sbis")
(defparameter *ai-requests* "relits.test1134.ai.requests")
(defparameter *ai-responses* "relits.test1134.ai.responses.sbis")
(defparameter *inbox-directory* "inbox/")
(defparameter *demo-inbox-directory*  "/home/rmch/clserv/sbis-cl/from-sbis/")
(defparameter *spool-directory* "spool1134/")
(defparameter *offline-spool-directory* "spool1134-offline/")
(defparameter *ollama-model* "qwen3:4b-instruct")
(defparameter *download-interval* 300)
(defparameter *scan-interval* 3)
(defparameter *lookback-days* 2)
(defparameter *zip-charset* "CP866")
(defparameter *ai-policy* :test-create) ; or :review
(defparameter *download-interval* 300)
(defparameter *max-archive-bytes* (* 32 1024 1024))
(defparameter *max-file-bytes* (* 7 1024 1024))
;; Enable configured profiles; each account may serve multiple legal entities.
(defparameter *sbis-profiles*
  '((:id :RESVNEDR   :login "ResVnedr"   :password-env "SBIS_PASSWORD_1"  :enabled nil)
    (:id :RESVNEDR2  :login "ResVnedr2"  :password-env "SBIS_PASSWORD_2"  :enabled nil)
    (:id :RESVNEDR3  :login "ResVnedr3"  :password-env "SBIS_PASSWORD_3"  :enabled nil)
    (:id :RESVNEDR4  :login "ResVnedr4"  :password-env "SBIS_PASSWORD_4"  :enabled nil)
    (:id :RESVNEDR5  :login "ResVnedr5"  :password-env "SBIS_PASSWORD_5"  :enabled nil)
    (:id :RESVNEDR6  :login "ResVnedr6"  :password-env "SBIS_PASSWORD_6"  :enabled nil)
    (:id :RESVNEDR7  :login "ResVnedr7"  :password-env "SBIS_PASSWORD_7"  :enabled nil)
    (:id :RESVNEDR8  :login "ResVnedr8"  :password-env "SBIS_PASSWORD_8"  :enabled nil)
    (:id :RESVNEDR9  :login "ResVnedr9"  :password-env "SBIS_PASSWORD_9"  :enabled nil)
    (:id :RESVNEDR10 :login "ResVnedr10" :password-env "SBIS_PASSWORD_10" :enabled nil)
    (:id :RESVNEDR11 :login "ResVnedr11" :password-env "SBIS_PASSWORD_11" :enabled nil)
    (:id :RESVNEDR12 :login "ResVnedr12" :password-env "SBIS_PASSWORD_12" :enabled nil)))







