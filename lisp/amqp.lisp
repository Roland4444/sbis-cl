(in-package #:sbis-service)

(defvar *transport-log* nil)
(defvar *transport-lock* (sb-thread:make-mutex :name "transport-log"))
(defun transport-ms ()
  (floor (* 1000 (get-internal-real-time)) internal-time-units-per-second))
(defun transport-wall-ms ()
  ;; Linux SBCL host: libc timeval. Fall back to whole seconds if unavailable.
  (handler-case
      (cffi:with-foreign-object (tv :long 2)
        (if (zerop (cffi:foreign-funcall "gettimeofday" :pointer tv :pointer (cffi:null-pointer) :int))
            (values (+ (* 1000 (cffi:mem-aref tv :long 0))
                       (floor (cffi:mem-aref tv :long 1) 1000)) 1)
            (values (* 1000 (- (get-universal-time) 2208988800)) 1000)))
    (error () (values (* 1000 (- (get-universal-time) 2208988800)) 1000))))
(defun transport-event (event id &rest fields)
  ;; No payloads, URLs, credentials or exception text. Best-effort logging.
  (unless *transport-log* (return-from transport-event nil))
  (handler-case
      (multiple-value-bind (wall precision) (transport-wall-ms)
        (let ((row (apply #'json-object "unix_ms" wall "wall_precision_ms" precision
                           "mono_ms" (transport-ms) "pid" (sb-posix:getpid) "event" event
                           "id" (if (safe-id-p id) id "-") fields)))
        (sb-thread:with-mutex (*transport-lock*)
          (ensure-directories-exist *transport-log*)
          (with-open-file (s *transport-log* :direction :output :if-exists :append
                             :if-does-not-exist :create :external-format :utf-8)
            (write-line (json-write row) s)
            (finish-output s)))))
    (error () (format *error-output* "~&[TRANSPORT] diagnostic write failed~%")))
  nil)
(defun transport-span (event id fn &rest fields)
  (unless *transport-log* (return-from transport-span (funcall fn)))
  (let ((start (transport-ms)) (ok nil))
    (apply #'transport-event (concatenate 'string event "_BEGIN") id fields)
    (unwind-protect
         (multiple-value-prog1 (funcall fn) (setf ok t))
      (apply #'transport-event (concatenate 'string event "_END") id
             "elapsed_ms" (- (transport-ms) start) "outcome" (if ok "returned" "unwound") fields))))


(defun validate-rabbit-config ()
  (unless (and (stringp *amqp-url*) (>= (length *amqp-url*) 8)
               (string= "amqps://" *amqp-url* :end2 8)
               (not (search "CHANGE_ME" *amqp-url*)))
    (error "Set AMQPS URL in config.lisp"))
  t)

(defmacro with-rabbit (() &body body)
  `(let ((url *amqp-url*))
     (validate-rabbit-config)
     (cl-bunny:with-connection (url)
       (cl-bunny:with-channel () ,@body))))

(defun call-with-rabbit (fn)
  "Compatibility wrapper for earlier diagnostic commands; argument is the connection."
  (with-rabbit () (funcall fn cl-bunny:*connection*)))

(defun test-rabbit ()
  "Connect and passively check the existing queues. No publishing or consuming."
  (with-rabbit ()
    (dolist (name (list *bitrix-requests* *bitrix-responses*
                        *ai-requests* *ai-responses*))
      (cl-bunny:queue.declare :name name :passive t)
      (format t "~&QUEUE OK: ~A~%" name))
    (format t "~&RabbitMQ connection OK~%")
    t))

(defun confirmed-publish (queue reply-queue typ id bytes)
  (transport-span "PUBLISH_CONFIRM" id
    (lambda ()
      (multiple-value-bind (message acked)
          (cl-bunny:publish (cl-bunny:exchange.default) bytes
                            :routing-key queue :mandatory t :nowait nil
                            :properties (list :content-type "application/x-protobuf"
                                              :delivery-mode 2 :type typ
                                              :message-id id :correlation-id id
                                              :reply-to reply-queue))
        (declare (ignore message))
        (unless acked (error "RabbitMQ publish not confirmed: ~A" id))))
    "queue" queue "kind" typ "bytes" (length bytes)))

(defun publish-file (path queue reply typ)
  (let ((id (pathname-name path)))
    (unless (safe-id-p id) (error "Unsafe request ID"))
    (transport-span "PUBLISH_FILE" id
      (lambda ()
        (let ((data (read-octets path)))
          (when (> (length data) (* 8 1024 1024)) (error "Request exceeds MVP limit"))
          (with-rabbit ()
            (cl-bunny:queue.declare :name queue :passive t)
            (cl-bunny:queue.declare :name reply :passive t)
            (cl-bunny:channel.confirm)
            (confirmed-publish queue reply typ id data))
          (let ((dst (spool-path (format nil "sent/~A.~A" id (pathname-type path)))))
            (ensure-directories-exist dst)
            (uiop:rename-file-overwriting-target path dst))
          (format t "~&Published ~A (confirmed)~%" id)))
      "queue" queue "kind" typ)))

(defun outbox-selected-p (path selected)
  (let* ((req (pathname-name path)) (split (search "--" req))
         (id (and split (subseq req 0 split))))
    (and id (or (null selected)
                (if (functionp selected) (funcall selected id) (member id selected :test #'equal)))
         (let ((state (state-read id)))
           (and (equal (jget state "request_id") req)
                (equal (pending-kind state) (pathname-type path)))))))
(defun outbox-loop (&optional selected)
  (loop until (worker-stop-requested-p) do
    (dolist (kind '("invoice" "ai"))
      (dolist (path (directory (spool-path (format nil "outbox/*.~A" kind))))
        (when (and (not (worker-stop-requested-p)) (outbox-selected-p path selected))
          (handler-case
              (if (equal kind "invoice")
                  (publish-file path *bitrix-requests* *bitrix-responses* "InvoiceCreate")
                  (publish-file path *ai-requests* *ai-responses* "AiRequest"))
            (error (e) (format *error-output* "~&Publish ~A failed (~A); will retry~%" (pathname-name path) (type-of e)))))))
    (sleep 2)))
(defun handle-rabbit-response (message kind)
  (let* ((id (cl-bunny:message-correlation-id message))
         (body (cl-bunny:message-body message)))
    (transport-span "CALLBACK" id
      (lambda ()
        (let ((fields (transport-span "DECODE" id
                        (lambda ()
                          (and (safe-id-p id)
                               (typep body '(vector (unsigned-byte 8)))
                               (<= (length body) (* 8 1024 1024))
                               (equal (cl-bunny:message-content-type message) "application/x-protobuf")
                               (equal (cl-bunny:message-type message)
                                      (if (string= kind "ai") "AiResponse" "BitrixResponse"))
                               (handler-case (decode-flat body) (error () nil)))))))
          (if (not (and fields (equal id (text-field fields 1))))
              (transport-span "NACK" id (lambda () (cl-bunny:message.nack message :requeue nil)))
              (let ((path (spool-path (format nil "responses/~A/~A-~A.pb" kind id (sha256 body)))))
                (transport-span "DISK_WRITE" id (lambda () (durable-write path body)))
                (transport-span "ACK_CALL" id (lambda () (cl-bunny:message.ack message)))
                (if (string= kind "ai")
                    (format t "~&AI ~A success=~A~%" id (cdr (assoc 2 fields)))
                    (format t "~&BITRIX ~A status=~A item_id=~A~%" id (text-field fields 2) (cdr (assoc 3 fields))))))))
      "kind" kind "bytes" (if (typep body 'vector) (length body) 0)
      "delivery_tag" (cl-bunny:message-delivery-tag message)
      "redelivered" (if (cl-bunny:message-redelivered-p message) "yes" "no"))))

;; The consumer owns a single continuous CL-BUNNY consume call. The control
;; thread only closes its channel on shutdown, after any active callback has
;; returned. It never interrupts the receiver or polls RabbitMQ for messages.
(defun call-with-response-stop (setup-fn consume-fn close-fn callback-fn id queue)
  (let ((gate (sb-thread:make-mutex :name "SBIS-AMQP-CALLBACK"))
        (done (sb-thread:make-semaphore :count 0))
        (finished nil)
        (closing nil)
        (control *worker-control*)
        (closer nil))
    (labels ((dispatch (message)
               (sb-thread:with-mutex (gate)
                 ;; A delivery already in the mailbox during shutdown must not
                 ;; be ACKed unless it was saved. Channel close requeues it.
                 (unless (or closing (worker-stop-requested-p))
                   (funcall callback-fn message))))
             (close-on-stop ()
               (let ((*worker-control* control))
                 (loop
                   (when (sb-thread:wait-on-semaphore done :timeout 0.1) (return))
                   (when (worker-stop-requested-p)
                     (sb-thread:with-mutex (gate)
                       (unless finished
                         (setf closing t)
                         (handler-case
                             (transport-span "CONSUMER_CLOSE" id close-fn "queue" queue)
                           (error (e)
                             (transport-event "CONSUMER_CLOSE_ERROR" id "queue" queue
                                              "condition" (princ-to-string (type-of e)))
                             (format *error-output* "~&[AMQP] Close failed (~A)~%" (type-of e))))))
                     (return))))))
      (unwind-protect
           (progn
             (funcall setup-fn #'dispatch)
             (when control
               (setf closer (sb-thread:make-thread #'close-on-stop :name "SBIS-AMQP-STOP")))
             (funcall consume-fn))
        (sb-thread:with-mutex (gate) (setf finished t))
        (when closer
          (sb-thread:signal-semaphore done)
          (sb-thread:join-thread closer))))))

(defun response-loop (queue kind &optional probe-id)
  (let ((id (or probe-id kind)))
    (transport-span "CONSUMER" id
      (lambda ()
        (transport-event "CONNECT_BEGIN" id "queue" queue)
        (with-rabbit ()
          (let* ((q (cl-bunny:queue.declare :name queue :passive t))
                 (channel cl-bunny:*channel*))
            (cl-bunny:qos :prefetch-count 1)
            (call-with-response-stop
             (lambda (callback)
               (cl-bunny:subscribe q callback :type :sync :no-ack nil
                                   :on-cancel (lambda (consumer)
                                                (declare (ignore consumer))
                                                (error "RabbitMQ cancelled response consumer")))
               (transport-event "SUBSCRIBED" id "queue" queue
                                "mode" "continuous-sync"
                                "heartbeat_sec" (ignore-errors
                                                  (cl-bunny:connection-heartbeat cl-bunny:*connection*)))
               (format t "~&[AMQP] READY ~A (continuous consume)~%" queue)
               (finish-output))
             (lambda ()
               (handler-case
                   (cl-bunny:consume :one-shot nil :timeout 1)
                 ((or cl-bunny:channel-closed-error cl-bunny:connection-closed-error) (e)
                   (unless (worker-stop-requested-p)
                     (transport-event "CONSUMER_ERROR" id "queue" queue
                                      "condition" (princ-to-string (type-of e)))
                     (error e)))
                 (error (e)
                   (transport-event "CONSUMER_ERROR" id "queue" queue
                                    "condition" (princ-to-string (type-of e)))
                   (error e))))
             (lambda ()
               (when (cl-bunny:channel-open-p channel)
                 (cl-bunny:channel.close 200 0 0 :channel channel)))
             (lambda (message) (handle-rabbit-response message kind)) id queue))))
      "queue" queue)))
