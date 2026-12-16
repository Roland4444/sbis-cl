(in-package #:sbis-service)
(defvar *retain-spool-lock* nil)
(define-condition transport-worker-stuck (error) ()
  (:report (lambda (c stream) (declare (ignore c))
             (write-string "Worker did not stop safely; exit this SBCL process and inspect service.lock before restarting" stream))))
(defun start-thread (name fn)
  (let ((spool *spool-directory*) (inbox *inbox-directory*) (control *worker-control*))
    (sb-thread:make-thread
      (lambda ()
        (let ((*spool-directory* spool) (*inbox-directory* inbox) (*worker-control* control))
          (loop until (worker-stop-requested-p) do
            (handler-case (funcall fn)
              (error (e) (unless (worker-stop-requested-p)
                           (format *error-output* "~&[~A] error (~A), reconnect in 5s~%" name (type-of e)))))
            (unless (worker-stop-requested-p) (sleep 5))))) :name name)))
(defun stop-threads (threads)
  ;; Never interrupt an in-flight durable write / ACK in a controlled worker.
  (request-worker-stop)
  (if *worker-control*
      (loop repeat 300 while (some #'sb-thread:thread-alive-p threads) do (sleep 0.1))
      (dolist (th threads)
        (when (sb-thread:thread-alive-p th) (ignore-errors (sb-thread:terminate-thread th)))))
  (when (some #'sb-thread:thread-alive-p threads)
    (setf *retain-spool-lock* t)
    (error 'transport-worker-stuck))
  (dolist (th threads)
    (ignore-errors (sb-thread:join-thread th :timeout 5 :default :timeout))))
(defun call-with-spool-lock (fn)
  ;; One live Lisp instance per spool and test queue set. Stale lock requires explicit inspection.
  (let* ((*retain-spool-lock* nil) (path (spool-path "service.lock")) (stream (progn (ensure-directories-exist path) (open path :direction :output :if-exists nil :if-does-not-exist :create))))
    (unless stream (error "Spool already locked: ~A; do not run demo and pilot together" path))
    (unwind-protect
         (progn (format stream "pid=~D time=~D~%" (sb-posix:getpid) (get-universal-time)) (close stream) (funcall fn))
      (ignore-errors (close stream))
      (unless *retain-spool-lock* (ignore-errors (delete-file path))))))
(defun start-io-workers (&optional selected)
  (list (start-thread "OUTBOX" (lambda () (outbox-loop selected)))
        (start-thread "AI-RESPONSE" (lambda () (response-loop *ai-responses* "ai")))
        (start-thread "BITRIX-RESPONSE" (lambda () (response-loop *bitrix-responses* "bitrix")))))
(defvar *invoice-review-hook* nil)
(defun advance-jobs (ids)
  (dolist (id ids)
    (handler-case (progn (activate-split-child id) (apply-job-response id)
                         (when (and *invoice-review-hook* (equal (status-of id) "MANUAL_REVIEW"))
                           (funcall *invoice-review-hook* id)))
      (error (e) (format *error-output* "~&Job ~A progress failed: ~A~%" id e)))))
(defun job-summary (ids)
  (loop for id in ids for s = (state-read id) collect
    (list :job id :status (jget s "status") :item-id (jget s "item_id") :error (jget s "error"))))
(defun print-job-summary (ids)
  (dolist (r (job-summary ids)) (format t "~&~S~%" r)))
(defun test-process-guids (guids &key (root *demo-inbox-directory*) (mode :offline) (timeout 600) resubmit)
  "Offline: no network; isolated spool. Integration: publish selected jobs and wait for Rust responses.
  Rust BITRIX_MODE controls dry-run versus real TEST 1134 writes. Never run with pilot."
  (unless (and (listp guids) guids) (error "Provide a nonempty GUID list"))
  (unless (member mode '(:offline :integration)) (error "Use :offline or :integration"))
  (let* ((*worker-control* (make-worker-control))
         (*spool-directory* (absolute-directory (if (eq mode :offline) *offline-spool-directory* *spool-directory*) :create t)))
    (call-with-spool-lock
      (lambda ()
        (when (eq mode :integration) (validate-rabbit-config))
        (let* ((report (scan-once root :guids guids)) (ids (expand-split-jobs (getf report :jobs))))
          (format t "~&Selected pairs=~D; GUIDs found=~S; missing=~S; jobs=~D~%" (getf report :pairs) (getf report :found) (getf report :missing) (length ids))
          (when resubmit
            (dolist (id ids)
              (when (member (status-of id) '("DRY_RUN" "RETRY_REQUIRED" "RECONCILE" "AI_FAILED") :test #'equal) (retry-job id))))
          (when (and (eq mode :integration) ids (some #'split-or-pending-p ids))
            (multiple-value-bind (selected register) (range-job-selection)
              (dolist (id ids) (funcall register id))
              (let ((threads (start-io-workers selected)) (deadline (+ (get-universal-time) timeout)))
                (unwind-protect
                     (loop (advance-jobs ids)
                           (setf ids (expand-split-jobs ids))
                           (dolist (id ids) (funcall register id))
                           (unless (some #'split-or-pending-p ids) (return))
                           (when (>= (get-universal-time) deadline) (format t "~&Timeout: pending requests remain durable; rerun the same GUID later~%") (return))
                           (sleep 1))
                  (stop-threads threads)))))
          (print-job-summary ids)
          (values report (job-summary ids)))))))
(defun demo-invoice (guid &key (root *demo-inbox-directory*) (mode :offline) (timeout 600) resubmit)
  (test-process-guids (list guid) :root root :mode mode :timeout timeout :resubmit resubmit))
(defun scan-enabled-profiles (root profiles cache)
  "Only directories of enabled profiles; never walk a sibling range/inbox."
  (let ((jobs nil) (errors nil) (pairs 0) (found nil))
    (dolist (profile profiles)
      (let ((dir (profile-directory root profile)))
        (when (uiop:directory-exists-p dir)
          (let ((r (scan-once dir :cache cache)))
            (setf jobs (append (getf r :jobs) jobs)
                  errors (append (getf r :errors) errors)
                  found (append (getf r :found) found))
            (incf pairs (getf r :pairs))))))
    (list :jobs (remove-duplicates jobs :test #'equal) :errors errors
          :found (remove-duplicates found :test #'equal) :pairs pairs)))

(defun range-dates (dates)
  "A single date or inclusive (date-from date-to), DD.MM.YYYY / YYYY-MM-DD."
  (unless (and (listp dates) (<= 1 (length dates) 2))
    (error "Provide a list of one date or (date-from date-to)"))
  (let ((from (date-iso (first dates))) (to (date-iso (if (cdr dates) (second dates) (first dates)))))
    (unless (and from to (not (string> from to))) (error "Invalid date range ~S" dates))
    (values from to)))

(defun iso-to-sbis-date (date)
  (format nil "~A.~A.~A" (subseq date 8 10) (subseq date 5 7) (subseq date 0 4)))

(defun directory-overlap-p (a b)
  (let ((x (namestring a)) (y (namestring b)))
    (or (and (<= (length x) (length y)) (string= x y :end2 (length x)))
        (and (<= (length y) (length x)) (string= y x :end2 (length y))))))

(defun prepare-range-root (root from to suffix profiles)
  "Bind a download directory to exactly one range, profile set and suffix.
A pre-existing unmarked archive directory is deliberately not a range inbox."
  (let* ((marker (merge-pathnames "range-run.json" root))
         (ids (sort (mapcar #'profile-id profiles) #'string<))
         (suffix (or suffix ""))
         (spool (namestring *spool-directory*)))
    (cond ((probe-file marker)
           (let ((m (json-read (read-text marker))))
             (unless (and (equal from (jget m "from")) (equal to (jget m "to"))
                          (equal suffix (jget m "suffix")) (equal ids (jget m "profiles"))
                          (equal spool (jget m "spool")))
               (error "Range directory belongs to another range/profile set/suffix/spool: ~A" root))))
          (t
           (when (or (manifest-files root)
                     (some (lambda (p) (and (uiop:directory-exists-p (profile-directory root p))
                                           (some #'guid-from-path (uiop:directory-files (profile-directory root p))))) profiles))
             (error "Use a new empty range directory; unmarked archives are not imported: ~A" root))
           (write-json marker (json-object "from" from "to" to "suffix" suffix
                                           "profiles" (coerce ids 'vector) "spool" spool))))
    marker))

(defun range-job-selection ()
  "A thread-safe, dynamically growing allowlist for the existing outbox worker."
  (let ((ids (make-hash-table :test 'equal)) (lock (sb-thread:make-mutex :name "RANGE-JOBS")))
    (values (lambda (id) (sb-thread:with-mutex (lock) (gethash id ids)))
            (lambda (id) (sb-thread:with-mutex (lock)
                           (prog1 (not (gethash id ids)) (setf (gethash id ids) t)))))))

(defun range-package-issues (root profiles)
  ;; Archive-level problems are recorded separately from per-job states.
  (loop for profile in profiles for dir = (profile-directory root profile)
        when (uiop:directory-exists-p dir) append
          (loop for p in (manifest-files dir) for g = (guid-from-path p)
                for record = (spool-path (format nil "packages/~A-~A.json" (profile-for-path p) g))
                when (and (probe-file (make-pathname :type "zip" :defaults p)) (probe-file record)) append
                  (loop for issue in (jget (json-read (read-text record)) "issues")
                        collect (json-object "profile" (profile-for-path p) "guid" g
                                             "file" (jget issue "file") "error" (jget issue "error"))))))

(defun range-report (root from to suffix downloads scan ids started timed-out profiles)
  (let* ((summary (job-summary ids))
         (download-failed (loop for d in downloads sum (getf d :failed)))
         (archive-errors (getf scan :errors))
         (issues (range-package-issues root profiles))
         (pending (count-if #'split-or-pending-p ids))
         (review (count-if (lambda (j) (member (getf j :status)
                        '("MANUAL_REVIEW" "AI_FAILED" "RECONCILE" "REJECTED" "RETRY_REQUIRED") :test #'equal)) summary))
         (counts (make-hash-table :test 'equal))
         (elapsed (- (get-universal-time) started)))
    (dolist (j summary) (incf (gethash (or (getf j :status) "UNKNOWN") counts 0)))
    (let ((result (json-object "from" from "to" to "suffix" suffix "elapsed_seconds" elapsed
                    "pairs" (getf scan :pairs) "jobs_count" (length ids) "pending" pending "review" review
                    "download_failed" download-failed "timed_out" (if timed-out "yes" "no")
                    "status_counts" counts
                    "downloads" (map 'vector (lambda (d) (json-object "profile" (getf d :profile)
                               "downloaded" (getf d :downloaded) "skipped" (getf d :skipped)
                               "failed" (getf d :failed) "error" (getf d :error))) downloads)
                    "archive_errors" (map 'vector (lambda (e) (json-object "guid" (first e) "error" (second e))) archive-errors)
                    "attachment_issues" (coerce issues 'vector)
                    "jobs" (map 'vector (lambda (j) (json-object "job" (getf j :job) "status" (getf j :status)
                               "item_id" (getf j :item-id) "error" (getf j :error))) summary))))
      (write-json (merge-pathnames "range-results.json" root) result)
      (format t "~&[RANGE DONE] pairs=~D jobs=~D pending=~D review=~D download_failed=~D archive_errors=~D attachment_issues=~D elapsed_sec=~D~%"
              (getf scan :pairs) (length ids) pending review download-failed (length archive-errors) (length issues) elapsed)
      (print-job-summary ids)
      (format t "~&[RANGE REPORT] ~A~%" (merge-pathnames "range-results.json" root))
      (finish-output)
      (values result (or timed-out (plusp pending) (plusp download-failed) archive-errors issues) summary))))

(defun test-create-from-range (dates &key directory suffix (timeout 14400) resubmit)
  "Download one inclusive day/range for enabled profiles, watch concurrently and
  wait for AI and CRM. TIMEOUT is the drain limit in seconds AFTER downloading.
  :RESUBMIT T retries DRY_RUN jobs with their original immutable protobuf only.
  Rust BITRIX_MODE controls dry-run or approved test-write. No production writes."
  (unless (and (integerp timeout) (plusp timeout)) (error "Timeout must be positive seconds"))
  (multiple-value-bind (from to) (range-dates dates)
    (let* ((profiles (enabled-profiles-required))
           (suffix (normalize-title-suffix suffix))
           (*spool-directory* (absolute-directory *spool-directory* :create t))
           (root (absolute-directory (or directory (format nil "range-inbox/~A--~A/" from to)) :create t))
           (live-root (absolute-directory *inbox-directory* :create t))
           (*invoice-title-suffix* suffix)
           (*invoice-title-mode* "test")
           (*worker-control* (make-worker-control))
           (started (get-universal-time)))
      (when (or (directory-overlap-p root live-root) (directory-overlap-p root *spool-directory*))
        (error "Range directory must be separate from realtime inbox and spool"))
      (validate-rabbit-config)
      (call-with-spool-lock
       (lambda ()
         (prepare-range-root root from to suffix profiles)
         (multiple-value-bind (selected register) (range-job-selection)
           (let ((threads nil) (downloader nil) (downloads nil) (download-done nil)
                 (deadline nil) (timed-out nil) (cache (make-hash-table :test 'equal))
                 (scan nil) (ids nil) (control *worker-control*))
             (unwind-protect
                  (progn
                    (setf threads (start-io-workers selected))
                    ;; The calling thread is the watcher. Downloading progresses independently.
                    (setf downloader (sb-thread:make-thread
                       (lambda ()
                         (let ((*worker-control* control))
                           (download-profiles-sequentially
                            profiles root (iso-to-sbis-date from) (iso-to-sbis-date to))))
                       :name "SBIS-RANGE-DOWNLOADER"))
                    (loop
                      ;; Join before the final scan, not after: the downloader can publish
                      ;; another ready ZIP between a scan and its final return.
                      (when (and (not download-done) (not (sb-thread:thread-alive-p downloader)))
                        (setf downloads (sb-thread:join-thread downloader)
                              download-done t deadline (+ (get-universal-time) timeout))
                        (format t "~&[RANGE] download complete; draining selected jobs~%"))
                      (setf scan (scan-enabled-profiles root profiles cache))
                      (dolist (id (expand-split-jobs (getf scan :jobs)))
                        (when (funcall register id)
                          (push id ids)
                          (when (and resubmit (equal (status-of id) "DRY_RUN")) (retry-job id))))
                      (advance-jobs ids)
                      (dolist (id (expand-split-jobs ids))
                        (when (funcall register id) (push id ids)))
                      (when download-done
                        (unless (some #'split-or-pending-p ids) (return))
                        (when (>= (get-universal-time) deadline) (setf timed-out t) (return)))
                      (sleep *scan-interval*))
                    (multiple-value-bind (report incomplete summary)
                        (range-report root from to suffix downloads scan ids started timed-out profiles)
                      (when incomplete (error "Range incomplete; inspect range-results.json; rerun the same range to resume"))
                      (values report summary)))
               (stop-threads (if (and downloader (sb-thread:thread-alive-p downloader))
                                 (cons downloader threads) threads))))))))))

(defun run-pilot (&key (root *inbox-directory*) (poll-interval *realtime-poll-interval*))
  "Realtime: one SBIS downloader for all enabled profiles, shared watcher/state
machine, durable outbox and two response consumers. Existing spool resumes."
  (unless (and (realp poll-interval) (plusp poll-interval)) (error "Invalid polling interval"))
  (let* ((*inbox-directory* (absolute-directory root :create t))
         (*spool-directory* (absolute-directory *spool-directory* :create t))
         (*invoice-title-suffix* "[LIVE]")
         (*invoice-title-mode* "live")
         (*worker-control* (make-worker-control))
         (profiles (enabled-profiles-required)))
    (when (or (probe-file (merge-pathnames "range-run.json" *inbox-directory*))
              (directory-overlap-p *inbox-directory* *spool-directory*))
      (error "Realtime inbox must be separate from range inbox and spool"))
    (validate-rabbit-config)
    (call-with-spool-lock
     (lambda ()
       (let ((threads nil) (cache (make-hash-table :test 'equal)) (inbox *inbox-directory*))
         (unwind-protect
              (progn
                (setf threads (start-io-workers))
                (push (start-thread "SBIS-DOWNLOADER"
                        (lambda () (realtime-downloader-loop profiles inbox poll-interval)))
                      threads)
                (format t "~&[REALTIME] downloader_threads=1 profiles=~S pause_after_cycle=~A scan_interval=~A inbox=~A~%"
                        (mapcar #'profile-id profiles) poll-interval *scan-interval* inbox)
                (loop (handler-case (scan-enabled-profiles inbox profiles cache)
                        (error (e) (format *error-output* "~&Scanner failed: ~A~%" e)))
                      (advance-jobs (all-job-ids))
                      (sleep *scan-interval*)))
           (stop-threads threads)))))))
(declaim (ftype function run-tests))
(defun main (&optional (args (cdr sb-ext:*posix-argv*)))
  (cond ((null args) (run-pilot))
        ((equal (first args) "--pilot") (run-pilot))
        ((equal (first args) "--test") (run-tests))
        ((equal (first args) "--demo") (test-process-guids (rest args) :mode :integration))
        ((equal (first args) "--offline") (test-process-guids (rest args) :mode :offline))
        (t (error "Use --pilot | --demo GUID... | --offline GUID... | --test"))))
