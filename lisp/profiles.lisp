(in-package #:sbis-service)
(defun enabled-profiles ()
  (let ((seen (make-hash-table :test 'equal)) (out nil))
    (dolist (p *sbis-profiles* (nreverse out))
      (when (getf p :enabled)
        (let ((id (normalize-target-id (getf p :id))))
          (when (gethash id seen) (error "Duplicate configured profile ID ~A" id))
          (unless (nonblank (getf p :login)) (error "Missing login for ~A" id))
          (setf (gethash id seen) t) (push p out))))))
(defun profile-password (p)
  (or (nonblank (getf p :password))
      (let ((env (nonblank (getf p :password-env)))) (when env (env-required env)))
      (error "Missing profile password")))
(defun sbis-date (ut)
  (multiple-value-bind (sec min hour day month year) (decode-universal-time ut)
    (declare (ignore sec min hour)) (format nil "~2,'0D.~2,'0D.~4,'0D" day month year)))
(defun profile-dates (p)
  (let ((now (get-universal-time)))
    (values (or (getf p :date-from) (sbis-date (- now (* *lookback-days* 86400))))
            (or (getf p :date-to) (sbis-date now)))))
(defun download-profile (profile root date-from date-to &key guid)
  (let* ((id (normalize-target-id (getf profile :id)))
         (dir (merge-pathnames (format nil "~A/" id) (absolute-directory root :create t))))
    (format t "~&Downloading profile ~A: ~A -> ~A~%" id date-from date-to)
    (download-sbis-incoming-with-meta (getf profile :login) (profile-password profile) date-from date-to dir :guid guid)))
(defun download-cycle (&optional (root *inbox-directory*))
  "Sequential across profiles, asynchronous relative to archive watcher."
  (dolist (p (enabled-profiles))
    (let ((id (normalize-target-id (getf p :id))))
      (handler-case
          (multiple-value-bind (from to) (profile-dates p)
            (multiple-value-bind (downloaded skipped failed) (download-profile p root from to)
              (format t "~&Profile ~A: new=~D cached=~D failed=~D~%" id downloaded skipped failed)))
        (error (e) (format *error-output* "~&Profile ~A failed (~A); continue~%" id (type-of e)))))))
(defun downloader-loop () (loop (download-cycle) (sleep *download-interval*)))
(defun test-download-guid (profile-id guid date-from date-to &key (root *demo-inbox-directory*))
  "Optional fetch of a single GUID. No background processing or RabbitMQ."
  (let ((p (find (normalize-target-id profile-id) *sbis-profiles* :test #'equal :key (lambda (x) (normalize-target-id (getf x :id))))))
    (unless p (error "Unknown profile ~A" profile-id))
    (download-profile p root date-from date-to :guid (normalize-guid guid))))

;; New realtime setting; existing config.lisp may override it with DEFPARAMETER.
;; The old *download-interval* remains available for the legacy downloader-loop.
(defvar sbis-config:*realtime-poll-interval* 15)

(defun profile-id (profile)
  (normalize-target-id (getf profile :id)))

(defun enabled-profiles-required ()
  (let ((profiles (enabled-profiles)))
    (unless profiles (error "No enabled SBIS profiles in config.lisp"))
    ;; Fail before starting any downloads if a profile is incomplete.
    (dolist (p profiles) (profile-password p))
    profiles))

(defun profile-directory (root profile)
  (merge-pathnames (format nil "~A/" (profile-id profile)) root))

(defun poll-profile-once (profile root from to)
  "Return a printable summary; never report failed calls as successful."
  (let ((id (profile-id profile)))
    (handler-case
        (multiple-value-bind (downloaded skipped failed) (download-profile profile root from to)
          (format t "~&[DOWNLOAD] profile=~A from=~A to=~A new=~D cached=~D failed=~D~%"
                  id from to downloaded skipped failed)
          (list :profile id :downloaded downloaded :skipped skipped :failed failed))
      (error (e)
        (format *error-output* "~&[DOWNLOAD] profile=~A failed (~A)~%" id (type-of e))
        (list :profile id :downloaded 0 :skipped 0 :failed 1 :error (princ-to-string (type-of e)))))))

(defun download-profiles-sequentially (profiles root from to
                                      &key (poll-function #'poll-profile-once))
  "One caller, one profile at a time, in config order. Return per-profile results."
  (let ((results nil))
    (dolist (profile profiles (nreverse results))
      (when (worker-stop-requested-p) (return (nreverse results)))
      (push (funcall poll-function profile root from to) results))))

(defun realtime-download-cycle (profiles root
                                &key (now (get-universal-time))
                                  (poll-function #'poll-profile-once))
  "Snapshot today's local date for the whole pass; do not use lookback dates."
  (let ((today (sbis-date now)))
    (download-profiles-sequentially profiles root today today
                                    :poll-function poll-function)))

(defun realtime-downloader-loop (profiles root interval)
  "One downloader for all profiles. Sleep after each complete sequential pass."
  (loop until (worker-stop-requested-p) do
    (realtime-download-cycle profiles root)
    (let ((deadline (+ (get-internal-real-time)
                       (ceiling (* interval internal-time-units-per-second)))))
      (loop for remaining = (- deadline (get-internal-real-time))
            until (worker-stop-requested-p)
            while (plusp remaining)
            do (sleep (min 1 (/ remaining internal-time-units-per-second)))))))
