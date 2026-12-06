CREATE TABLE IF NOT EXISTS invoice_test_1134_operations (
  op_key TEXT PRIMARY KEY,
  body_hash TEXT NOT NULL,
  business_key TEXT NOT NULL UNIQUE,
  state TEXT NOT NULL,
  item_id BIGINT,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
