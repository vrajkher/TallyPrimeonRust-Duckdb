-- Payment terms templates, as ERPNext's Payment Terms Template with its rows
-- inline: each row is a share of the invoice and when it falls due. A party may name
-- the template its invoices use. Portable SQL.
CREATE SEQUENCE IF NOT EXISTS payment_terms_ids START 1;
CREATE TABLE IF NOT EXISTS payment_terms (
    id BIGINT PRIMARY KEY DEFAULT nextval('payment_terms_ids'),
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL UNIQUE,
    revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS payment_terms_rows (
    terms_id BIGINT NOT NULL,
    idx INTEGER NOT NULL,
    description VARCHAR,
    invoice_portion DECIMAL(9, 4) NOT NULL CHECK (invoice_portion > 0 AND invoice_portion <= 100),
    due_basis VARCHAR NOT NULL
        CHECK (due_basis IN ('days_after_invoice', 'days_after_month_end', 'months_after_month_end')),
    credit_days INTEGER NOT NULL DEFAULT 0 CHECK (credit_days >= 0),
    credit_months INTEGER NOT NULL DEFAULT 0 CHECK (credit_months >= 0),
    discount_percent DECIMAL(9, 4),
    discount_days INTEGER,
    PRIMARY KEY (terms_id, idx)
);

-- Common terms to start from.
INSERT INTO payment_terms (name, name_key) VALUES
    ('Due on receipt', 'due on receipt'),
    ('Net 15', 'net 15'),
    ('Net 30', 'net 30'),
    ('Net 60', 'net 60');
INSERT INTO payment_terms_rows (terms_id, idx, invoice_portion, due_basis, credit_days)
SELECT id, 1, 100, 'days_after_invoice',
       CASE name_key WHEN 'net 15' THEN 15 WHEN 'net 30' THEN 30 WHEN 'net 60' THEN 60 ELSE 0 END
FROM payment_terms;

ALTER TABLE parties ADD COLUMN payment_terms_id BIGINT;
