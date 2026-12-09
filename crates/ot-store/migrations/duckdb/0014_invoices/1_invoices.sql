-- Sales and purchase invoices, as Frappe Books' Books Sales Invoice and Books Purchase
-- Invoice. A submitted invoice posts one voucher (kind 'other'), named after it.
-- Amounts are decimals in the invoice currency; base_grand_total is in the company
-- currency. Portable SQL.
CREATE SEQUENCE IF NOT EXISTS invoice_ids START 1;
CREATE TABLE IF NOT EXISTS invoices (
    id BIGINT PRIMARY KEY DEFAULT nextval('invoice_ids'),
    kind VARCHAR NOT NULL CHECK (kind IN ('sales', 'purchase')),
    name VARCHAR NOT NULL UNIQUE,
    series VARCHAR NOT NULL,
    party_id BIGINT NOT NULL,
    -- The party's receivable or payable ledger.
    ledger_id BIGINT NOT NULL,
    invoice_date DATE NOT NULL,
    due_date DATE NOT NULL,
    currency VARCHAR NOT NULL,
    exchange_rate DECIMAL(24, 9) NOT NULL,
    discount_after_tax BOOLEAN NOT NULL DEFAULT FALSE,
    terms VARCHAR,
    net_total DECIMAL(24, 6) NOT NULL,
    total_discount DECIMAL(24, 6) NOT NULL,
    total_tax DECIMAL(24, 6) NOT NULL,
    grand_total DECIMAL(24, 6) NOT NULL,
    base_grand_total DECIMAL(24, 6) NOT NULL,
    outstanding DECIMAL(24, 6) NOT NULL,
    docstatus INTEGER NOT NULL DEFAULT 0 CHECK (docstatus IN (0, 1, 2)),
    -- The voucher a submitted invoice posted.
    voucher_id BIGINT,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS invoice_items (
    invoice_id BIGINT NOT NULL,
    idx INTEGER NOT NULL,
    item_id BIGINT NOT NULL,
    description VARCHAR,
    quantity DECIMAL(24, 6) NOT NULL,
    unit VARCHAR NOT NULL,
    rate DECIMAL(24, 6) NOT NULL,
    ledger_id BIGINT NOT NULL,
    tax_id BIGINT,
    discount_percent DECIMAL(9, 4),
    discount_amount DECIMAL(24, 6),
    hsn_code VARCHAR,
    amount DECIMAL(24, 6) NOT NULL,
    PRIMARY KEY (invoice_id, idx)
);

-- The invoice's tax per ledger, as saved; rate is empty when the rows taxed the
-- ledger at different rates.
CREATE TABLE IF NOT EXISTS invoice_taxes (
    invoice_id BIGINT NOT NULL,
    idx INTEGER NOT NULL,
    ledger_id BIGINT NOT NULL,
    rate DECIMAL(9, 4),
    amount DECIMAL(24, 6) NOT NULL,
    PRIMARY KEY (invoice_id, idx)
);
