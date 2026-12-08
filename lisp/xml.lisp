(in-package #:sbis-service)

;; XMLS receives a character stream, not raw octets. Decode the XML declaration
;; first, with the existing Babel dependency. No CFFI/libxml2 or XPath engine.
(defun decode-xml-octets (bytes)
  (unless (and (typep bytes '(vector (unsigned-byte 8)))
               (plusp (length bytes)) (<= (length bytes) *max-file-bytes*)
               (not (find 0 bytes)))
    (error "Unsupported XML size/encoding (UTF-16/32 not supported)"))
  (let* ((bom (and (>= (length bytes) 3)
                   (= (aref bytes 0) #xef) (= (aref bytes 1) #xbb)
                   (= (aref bytes 2) #xbf)))
         (start (if bom 3 0))
         ;; XML declarations in supported encodings are ASCII.
         (head (map 'string #'code-char
                    (subseq bytes start (min (length bytes) (+ start 1024)))))
         (declaration (when (starts-with head "<?xml")
                        (let ((end (search "?>" head)))
                          (unless end (error "Invalid or oversized XML declaration"))
                          (subseq head 0 (+ end 2)))))
         (encoding (when declaration
                     (nth-value 1 (cl-ppcre:scan-to-strings
                                   "(?i)\\bencoding\\s*=\\s*['\"]([^'\"]+)['\"]" declaration))))
         (name (if encoding (string-downcase (aref encoding 0)) "utf-8"))
         (format (cond ((member name '("utf-8" "utf8") :test #'equal) :utf-8)
                       ((member name '("windows-1251" "cp1251") :test #'equal) :cp1251)
                       ((member name '("us-ascii" "ascii") :test #'equal) :ascii)
                       (t (error "Unsupported XML encoding: ~A" name)))))
    (when (and bom (not (eq format :utf-8))) (error "XML BOM/encoding mismatch"))
    (babel:octets-to-string bytes :start start :encoding format)))

(defun check-xml-input (text)
  ;; Reject DTD/entity declarations before parsing, including in CP1251 input.
  ;; Bound nesting and start-tag size to avoid pathological parser recursion.
  (when (or (search "<!DOCTYPE" text :test #'char-equal)
            (search "<!ENTITY" text :test #'char-equal))
    (error "DTD/entities are not allowed"))
  (let ((depth 0) (pos 0) (len (length text)))
    (labels ((at (token) (and (<= (+ pos (length token)) len)
                              (string= token text :start2 pos :end2 (+ pos (length token)))))
             (skip (token from)
               (let ((end (search token text :start2 (+ pos from))))
                 (unless end (error "Unterminated XML markup"))
                 (setf pos (+ end (length token)))))
             (tag-end ()
               (let ((quote-char nil))
                 (loop for i from (1+ pos) below len for ch = (char text i) do
                   (when (> (- i pos) 65536) (error "Oversized XML tag"))
                   (cond (quote-char (when (char= ch quote-char) (setf quote-char nil)))
                         ((find ch '(#\' #\")) (setf quote-char ch))
                         ((char= ch #\>) (return-from tag-end i))))
               (error "Unterminated XML tag"))))
      (loop for next = (position #\< text :start pos) while next do
        (setf pos next)
        (cond ((at "<!--") (skip "-->" 4))
              ((at "<![CDATA[") (skip "]]>" 9))
              ((at "<?") (skip "?>" 2))
              ((at "<!") (error "Unsupported XML declaration"))
              (t (let ((end (tag-end)))
                   (cond ((at "</") (decf depth))
                         ((char= (char text (1- end)) #\/) nil)
                         (t (incf depth)))
                   (unless (<= 0 depth 128) (error "Invalid or excessive XML nesting"))
                   (setf pos (1+ end))))))
      (unless (zerop depth) (error "Unclosed XML elements"))))
  text)

(defun call-with-xml (bytes fn)
  (let ((text (check-xml-input (decode-xml-octets bytes))))
    (with-input-from-string (stream text)
      (let ((root (xmls:parse stream :compress-whitespace nil :quash-errors nil)))
        (unless (xmls:node-p root) (error "Malformed XML"))
        ;; XMLS returns after the root; reject extra content rather than quietly
        ;; processing the first of several documents. Legal trailing comments
        ;; and processing instructions are allowed.
        (let* ((tail (with-output-to-string (out)
                       (loop for ch = (read-char stream nil nil) while ch do (write-char ch out))))
               (pos 0) (len (length tail)))
          (loop
            (setf pos (or (position-if-not (lambda (c) (find c '(#\Space #\Tab #\Return #\Newline)))
                                            tail :start pos) len))
            (when (= pos len) (return))
            (let* ((comment (and (<= (+ pos 4) len) (string= "<!--" tail :start2 pos :end2 (+ pos 4))))
                   (processing-p (and (<= (+ pos 2) len) (string= "<?" tail :start2 pos :end2 (+ pos 2))))
                   (end (cond (comment (search "-->" tail :start2 (+ pos 4)))
                              (processing-p (search "?>" tail :start2 (+ pos 2))))))
              (unless end (error "Unexpected content after XML root"))
              (setf pos (+ end (if comment 3 2))))))
        (funcall fn root)))))

;; Static tree navigation for the existing four document formats.
;; Paths are ordinary lists of child tag names, optionally ending in an
;; attribute name prefixed with @. No runtime XPath or supplier templates.
(defparameter +commerceml-namespace+ "urn:1C.ru:commerceml_2")
(defun xml-node-matches-p (node tag)
  (and (xmls:node-p node)
       (let ((commerce (starts-with tag "c:")))
         (and (string= (xmls:node-name node) (if commerce (subseq tag 2) tag))
              (if commerce
                  (equal (xmls:node-ns node) +commerceml-namespace+)
                  (or (null (xmls:node-ns node)) (equal (xmls:node-ns node) "")))))))

(defun xml-attribute (node name)
  (loop for attr in (xmls:node-attrs node)
        when (and (string= (first attr) name) (not (getf (cddr attr) :attr-ns)))
          return (second attr)))

(defun xml-node-text (node)
  (with-output-to-string (out)
    (labels ((emit (n)
               (typecase n
                 (string (write-string n out))
                 (xmls:node (mapc #'emit (xmls:node-children n))))))
      (emit node))))

(defun xml-select-nodes (root path)
  "Return nodes in document order. Each step is an exact child name or a
   (name predicate) pair. The first step must match the root."
  (labels ((matches (node step)
             (if (consp step)
                 (and (xml-node-matches-p node (first step)) (funcall (second step) node))
                 (xml-node-matches-p node step))))
    (unless (and path (matches root (first path))) (return-from xml-select-nodes nil))
    (let ((nodes (list root)))
      (dolist (step (rest path) nodes)
        (setf nodes (loop for node in nodes append
                         (loop for child in (xmls:node-children node)
                               when (matches child step) collect child)))))))

(defun xml-values (root path)
  (let* ((last-step (car (last path)))
         (attribute-p (and (stringp last-step) (starts-with last-step "@")))
         (nodes (xml-select-nodes root (if attribute-p (butlast path) path))))
    (if attribute-p
        (loop for node in nodes for value = (xml-attribute node (subseq last-step 1))
              when value collect value)
        (mapcar #'xml-node-text nodes))))

(defun xml-string (root path) (nonblank (first (xml-values root path))))
(defun xml-count (root path) (length (xml-select-nodes root path)))
(defun xml-join (root path &optional (limit 20))
  (let ((values (xml-values root path)))
    (nonblank (format nil "~{~A~^; ~}"
                     (loop for value in values for i from 0 below limit
                           for clean = (nonblank value) when clean collect clean)))))

(defun xml-filter-attribute (name attribute value)
  (list name (lambda (node) (equal (xml-attribute node attribute) value))))
(defun xml-filter-child-text (name child value)
  (list name (lambda (node)
               (some (lambda (n) (and (xml-node-matches-p n child)
                                      (equal (xml-node-text n) value)))
                     (xmls:node-children node)))))
