(in-package #:sbis-service)
;; Based on the recovered sbis-unzip-correct.lisp (2026-11-19).
;; CL-ZIP reads entries; filenames are decoded from their original header bytes.
;; No libarchive, subprocess, or C locale conversion.
(defun read-zip-u16 (stream)
  (let ((a (read-byte stream nil nil))
        (b (read-byte stream nil nil)))
    (unless (and a b)
      (error "Оборванный ZIP-заголовок"))
    (+ a (ash b 8))))

(defun zip-entry-true-name (zip-path entry)
  "Читает исходные байты имени из локального заголовка ZIP.
   UTF-8 определяется флагом 11, иначе используется CP866."
  (with-open-file (in zip-path :element-type '(unsigned-byte 8))
    (let ((offset (zip::zipfile-entry-offset entry)))
      (unless (and (integerp offset) (>= offset 0))
        (error "Некорректное смещение ZIP-записи: ~S" offset))
      (file-position in offset)
      (let ((signature (make-array 4 :element-type '(unsigned-byte 8))))
        (unless (and (= 4 (read-sequence signature in))
                     (equalp signature #(80 75 3 4)))
          (error "Не найден локальный ZIP-заголовок по смещению ~D" offset)))
      (file-position in (+ offset 6))
      (let ((flags (read-zip-u16 in)))
        (when (or (logbitp 0 flags) (logbitp 6 flags))
          (error "Encrypted ZIP entry"))
        (file-position in (+ offset 26))
        (let* ((name-length (read-zip-u16 in))
               (name-bytes (make-array name-length
                                       :element-type '(unsigned-byte 8))))
          (file-position in (+ offset 30))
          (unless (= name-length (read-sequence name-bytes in))
            (error "Оборванное имя ZIP-записи"))
          (sb-ext:octets-to-string
           name-bytes
           :external-format (if (logbitp 11 flags) :utf-8 :cp866)))))))

(defstruct zip-member name bytes)
(defun zip-leaf (name) (subseq name (if (position #\/ name :from-end t) (1+ (position #\/ name :from-end t)) 0)))
(defun zip-stem (name) (let ((p (position #\. name :from-end t))) (if p (subseq name 0 p) name)))
(defun zip-root-p (name) (not (find #\/ name)))
(defun safe-member-p (name)
  (and (plusp (length name)) (not (char= (char name 0) #\/)) (not (find #\\ name)) (not (find #\: name))
       (notany (lambda (c) (< (char-code c) 32)) name)
       (every (lambda (x) (and (plusp (length x)) (not (member x '("." "..") :test #'equal))))
              (cl-ppcre:split "/" (string-right-trim "/" name)))))
(defun wanted-member-p (name)
  (or (and (zip-root-p name) (some (lambda (s) (ends-with name s)) '(".xml" ".pdf" ".doc" ".docx" ".xls" ".xlsx" ".sgn")))
      (and (starts-with name "PDF/") (= (count #\/ name) 1) (ends-with name ".pdf"))))

(defun safe-zip-destination (root name)
  (unless (safe-member-p name) (error "Unsafe ZIP member: ~S" name))
  ;; Native path parsing avoids treating literal glob characters as wildcards.
  (merge-pathnames (sb-ext:parse-native-namestring name) root))

(defun zip-path-exists-kind (path)
  (handler-case (logand (sb-posix:stat-mode (sb-posix:lstat (if (stringp path) path (sb-ext:native-namestring path)))) #o170000)
    (sb-posix:syscall-error (e)
      (if (= (sb-posix:syscall-errno e) sb-posix:enoent) nil (error e)))))

(defun safe-extract-member (root name directory-p bytes)
  ;; Never follow an existing symlink inside the destination directory.
  (let ((parts (cl-ppcre:split "/" (string-right-trim "/" name)))
        (dir root))
    (loop for tail on parts for part = (first tail)
          for is-dir = (or (rest tail) directory-p) do
      (let* ((p (safe-zip-destination dir (if is-dir (concatenate 'string part "/") part)))
             ;; lstat on a path with a trailing slash would follow a directory symlink.
             (kind (zip-path-exists-kind (string-right-trim "/" (sb-ext:native-namestring p)))))
        (unless (or (null kind) (= kind (if is-dir #o040000 #o100000)))
          (error "Unsafe existing extraction path: ~A" p))
        (if is-dir
            (progn (ensure-directories-exist (merge-pathnames "placeholder" p))
                   (setf dir p))
            (with-open-file (out p :direction :output :if-exists :supersede
                                 :if-does-not-exist :create :element-type '(unsigned-byte 8))
              (write-sequence bytes out)))))))

(defun unzip-cp866 (zip-path dest-dir &key collect-only)
  "Extract ZIP with CP866/UTF-8 names. In COLLECT-ONLY mode return selected
   members as the second value, without writing to disk or decoding XML bytes."
  (let ((root (uiop:ensure-directory-pathname dest-dir))
        (result nil) (count 0) (total 0) (seen (make-hash-table :test 'equal)))
    (with-open-file (s zip-path :element-type '(unsigned-byte 8))
      (when (> (file-length s) *max-archive-bytes*) (error "ZIP exceeds configured size")))
    (unless collect-only
      (when (equal (zip-path-exists-kind (string-right-trim "/" (sb-ext:native-namestring root))) #o120000)
        (error "Extraction destination is a symlink: ~A" root))
      (ensure-directories-exist (merge-pathnames "placeholder" root))
      (setf root (truename root)))
    (zip:with-zipfile (archive zip-path)
      (zip:do-zipfile-entries (name entry archive)
        (let* ((fixed-name (zip-entry-true-name zip-path entry))
               (directory-p (ends-with fixed-name "/"))
               (size (zip::zipfile-entry-size entry))
               (mode (zip::zipfile-entry-mode entry))
               (kind (if (integerp mode) (logand mode #o170000) 0)))
          (unless (and (safe-member-p fixed-name) (integerp size) (<= 0 size)
                       (member kind (if directory-p '(0 #o040000) '(0 #o100000))))
            (error "Unsafe ZIP entry: ~A" fixed-name))
          (when (> (incf count) 512) (error "Too many ZIP members"))
          (when (> (incf total size) (* 128 1024 1024)) (error "ZIP expanded limit exceeded"))
          (let ((key (string-downcase (string-right-trim "/" fixed-name))))
            (when (gethash key seen) (error "Duplicate ZIP entry: ~A" fixed-name))
            (setf (gethash key seen) t))
          (cond
            (directory-p (unless collect-only (safe-extract-member root fixed-name t nil)))
            ((and collect-only (wanted-member-p fixed-name))
             (if (or (ends-with fixed-name ".sgn") (> size *max-file-bytes*))
                 (push (make-zip-member :name fixed-name) result)
                 (let ((bytes (zip:zipfile-entry-contents entry)))
                   (unless (= (length bytes) size) (error "ZIP member size mismatch: ~A" fixed-name))
                   (push (make-zip-member :name fixed-name :bytes bytes) result))))
            ((not collect-only)
             (let ((bytes (zip:zipfile-entry-contents entry)))
               (unless (= (length bytes) size) (error "ZIP member size mismatch: ~A" fixed-name))
               (safe-extract-member root fixed-name nil bytes)))))))
    (values root (nreverse result))))

(defun unzip-all (root &optional separate-subdirs &rest options)
  "Recursively extract ZIP files. T creates a separate directory for each ZIP.
   ONLY-FILE restricts processing to a selected archive (no directory traversal).
   COLLECT-ONLY returns its selected members without filesystem extraction.
   STRICT propagates failures to the document pipeline."
  (destructuring-bind (&key only-file collect-only strict) options
    (let* ((root (absolute-directory root))
         (files (if only-file (list (merge-pathnames only-file)) (uiop:directory-files root)))
         (subdirs (unless only-file (uiop:subdirectories root)))
         (members nil))
    (labels ((extract-one (file)
               (let ((dest (if separate-subdirs
                               (merge-pathnames (make-pathname :directory (list :relative (pathname-name file))) root)
                               root)))
                 (format t "~&Распаковка архива: ~A~%" file)
                 (multiple-value-bind (dir entries) (unzip-cp866 file dest :collect-only collect-only)
                   (declare (ignore dir))
                   (setf members (nconc members entries))))))
      (dolist (file files)
        (when (string-equal (pathname-type file) "zip")
          (if strict (extract-one file)
              (handler-case (extract-one file)
                (error (e) (format *error-output* "~&Ошибка при распаковке ~A: ~A~%" file e))))))
      (dolist (dir subdirs)
        (multiple-value-bind (sub entries) (unzip-all dir separate-subdirs :collect-only collect-only :strict strict)
          (declare (ignore sub)) (setf members (nconc members entries)))))
    (values root members))))

(defun read-sbis-zip (path)
  ;; Filtered demo opens exactly one archive. The pipeline uses the same unzip-all
  ;; function, but returns byte vectors rather than writing untrusted paths.
  (nth-value 1 (unzip-all (uiop:pathname-directory-pathname path) t
                         :only-file path :collect-only t :strict t)))
