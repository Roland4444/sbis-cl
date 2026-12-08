#!/bin/bash
# Run from lisp/. No Quicklisp, no internal LOAD, no ASD for our own application.
set -euo pipefail
export LC_ALL=C.UTF-8
cd "$(dirname "$0")"
if [ "$#" -eq 0 ]; then set -- --eval '(sbis-service:run-pilot)'; fi
exec sbcl --noinform --non-interactive \
 --load dependencies.lisp --load package.lisp --load config.lisp \
 --load protobuf.lisp --load common.lisp --load downloader-meta.lisp \
 --load extractor.lisp --load xml.lisp --load invoice-xml.lisp --load pipeline.lisp \
 --load profiles.lisp --load amqp.lisp \
 --load main.lisp --load tests.lisp "$@"
