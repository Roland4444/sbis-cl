(in-package #:sbis-service)
;; Config contains no real credentials unless the user edits it to embed them.
(sb-ext:save-lisp-and-die "sbis-service" :toplevel #'main :executable t)
