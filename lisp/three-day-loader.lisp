;; Run from the SBIS lisp/ directory, preserve local config and profile settings.
(dolist (file '("dependencies" "package" "config" "protobuf" "common" "downloader-meta" "extractor" "xml"
                "invoice-xml" "pipeline" "profiles" "amqp" "main" "tests" "test-pdf" "test-contract"
                "test-contract-create" "test-contract-guid" "test-contract-range" "test-all-range"
                "transport-test" "manual-review" "three-day-test" "review-reclass"))
  (load (concatenate 'string file ".lisp")))
(unless (probe-file "review-local.lisp") (error "Create review-local.lisp from the supplied example"))
(load "review-local.lisp")
