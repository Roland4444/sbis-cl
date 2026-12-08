# Ollama-service v0.5.3 — native OCR
Based on v0.5-pilot. The RabbitMQ queues, message properties and service.proto are unchanged.
This is a source update, not a compiled or acceptance-tested release.

## Windows
1. Keep the existing .env (AMQP secret), update settings using .env.example.
2. Copy the three known working files from ID-Control into models/ocr:
   det.onnx, rec.onnx, dict.txt. The model preset is ppocr_v6_small, with
   explicit paths overriding it. The recognizer config is Cyrillic PP-OCRv5
   [3,48,320], batch_size=4, score=0.35. Model weights are not bundled.
3. Models and PDF mode are configured only in this service. Lisp does not send a model.
4. From ollama-service run:
   cargo check
   cargo test
   cargo run --release --bin pdf_probe -- "C:\\path\\invoice.pdf"
   cargo run --release
   The probe does not use RabbitMQ or Ollama. Add --show-text for local inspection.
   The probe prints document text only when explicitly requested.

## Modes
- auto: per-page text via pdf-extract 0.12.1, then Hayro + RapidOCR for pages
  with <80 alphanumeric characters or many invalid glyphs. This is a heuristic,
  not a guarantee of correct text (e.g. scanned regions inside text-rich pages).
  Sends joined text to OLLAMA_MODEL for the original prompt/schema.
- text: text only; fail if a page has insufficient text.
- ocr: Hayro + RapidOCR for every page, then OLLAMA_MODEL.
- vision: Hayro renders every page; send images to OLLAMA_VISION_MODEL.
  Explicit images in AiRequest also use OLLAMA_VISION_MODEL. Legacy AiRequest.model
  is ignored (wire compatibility, including previously queued messages).
  To force vision in PowerShell temporarily: $env:OLLAMA_PDF_MODE="vision"
  and remove it afterward with Remove-Item Env:OLLAMA_PDF_MODE.
- No automatic OCR-to-vision retry; failures return AiResponse error.
  No regex-only shortcut (generic prompt/JSON schema contract is retained).
  For scanned PDF the OCR worker pool is recreated per request, and each
  worker loads the models once and processes multiple pages.
- Limits remain 7 MiB PDF, 8 pages, 150k text chars, 16 MiB PNGs in vision.
  Images are rendered in memory (144 DPI up to 2400 pixels on long edge).
  No external pdftoppm/pdftotext/Python calls. ONNX Runtime still required.
- Existing dry-run and AI review safety policies are unchanged.
  Check extraction against real ground truth before permitting creation.
  This archive contains no real credentials and no model weights.
  Cargo check/test and runtime validation are required on the target machine;
  the packaging environment has no Rust toolchain.
