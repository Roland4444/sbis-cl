(require :asdf)
(require :sb-posix)
(let ((dir (merge-pathnames "common-lisp/" (user-homedir-pathname))))
  (when (probe-file dir)
    (asdf:initialize-source-registry
     `(:source-registry (:tree ,dir) :inherit-configuration))))
;; ASDF is only for third-party systems. No Quicklisp and no own ASD.
(dolist (system '("cl-bunny" "zip" "xmls" "ironclad" "babel" "cl-json"
                  "cl-ppcre" "dexador" "quri" "cl-cookie"))
  (asdf:load-system system))
