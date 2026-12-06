(in-package #:sbis-service)
;; Native library handles must be reopened in a restored image by CFFI/SBCL.
;; Config contains no real credentials unless the user edits it to embed them.
(sb-ext:save-lisp-and-die "sbis-service" :toplevel #'main :executable t)
