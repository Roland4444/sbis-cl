(in-package #:sbis-service)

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
  (multiple-value-bind (message acked)
      (cl-bunny:publish (cl-bunny:exchange.default) bytes
                        :routing-key queue :mandatory t :nowait nil
                        :properties (list :content-type "application/x-protobuf"
                                          :delivery-mode 2 :type typ
                                          :message-id id :correlation-id id
                                          :reply-to reply-queue))
    (declare (ignore message))
    (unless acked (error "RabbitMQ publish not confirmed: ~A" id))))

(defun publish-file (path queue reply typ)
  (let ((id (pathname-name path)))
    (unless (safe-id-p id) (error "Unsafe request ID"))
    (let ((data (read-octets path)))
      (when (> (length data) (* 8 1024 1024)) (error "Request exceeds MVP limit"))
      (with-rabbit ()
        ;; Passive declarations preserve the existing server-side DLQ arguments.
        (cl-bunny:queue.declare :name queue :passive t)
        (cl-bunny:queue.declare :name reply :passive t)
        (cl-bunny:channel.confirm)
        (confirmed-publish queue reply typ id data))
      (let ((dst (spool-path (format nil "sent/~A.~A" id (pathname-type path)))))
        (ensure-directories-exist dst)
        (uiop:rename-file-overwriting-target path dst))
      (format t "~&Published ~A (confirmed)~%" id))))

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
         (body (cl-bunny:message-body message))
         (fields (and (safe-id-p id)
                      (typep body '(vector (unsigned-byte 8)))
                      (<= (length body) (* 8 1024 1024))
                      (equal (cl-bunny:message-content-type message) "application/x-protobuf")
                      (equal (cl-bunny:message-type message)
                             (if (string= kind "ai") "AiResponse" "BitrixResponse"))
                      (handler-case (decode-flat body) (error () nil)))))
    (if (not (and fields (equal id (text-field fields 1))))
        (cl-bunny:message.nack message :requeue nil)
        (let ((path (spool-path (format nil "responses/~A/~A-~A.pb" kind id (sha256 body)))))
          ;; Disk errors propagate without ACK; closing connection requeues the delivery.
          (durable-write path body)
          (cl-bunny:message.ack message)
          (if (string= kind "ai")
              (format t "~&AI ~A success=~A~%" id (cdr (assoc 2 fields)))
              (format t "~&BITRIX ~A status=~A item_id=~A~%"
                      id (text-field fields 2) (cdr (assoc 3 fields))))))))

(defun response-loop (queue kind)
  (with-rabbit ()
    (let ((q (cl-bunny:queue.declare :name queue :passive t)))
      (cl-bunny:qos :prefetch-count 1)
      (cl-bunny:subscribe q (lambda (message) (handle-rabbit-response message kind))
                          :type :sync :no-ack nil)
      (format t "~&[AMQP] READY ~A~%" queue)
      (loop while (and (not (worker-stop-requested-p))
                       (cl-bunny:connection-open-p cl-bunny:*connection*)
                       (cl-bunny:channel-open-p))
            do (cl-bunny:consume :one-shot t :timeout 1)))))
