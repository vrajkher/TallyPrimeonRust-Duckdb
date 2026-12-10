-- Payments, as Frappe Books' Books Payment and Books Payment For: money received
-- from customers or paid to suppliers, allocated to their submitted invoices.
-- Amounts are in the company currency. A submitted payment posts one voucher, a
-- receipt or a payment, named after it. Portable SQL.
CREATE SEQUENCE IF NOT EXISTS payment_ids START 1;
CREATE TABLE IF NOT EXISTS payments (
    id BIGINT PRIMARY KEY DEFAULT nextval('payment_ids'),
    name VARCHAR NOT NULL UNIQUE,
    series VARCHAR NOT NULL,
    payment_type VARCHAR NOT NULL CHECK (payment_type IN ('receive', 'pay')),
    party_id BIGINT NOT NULL,
    -- The party's receivable or payable ledger.
    ledger_id BIGINT NOT NULL,
    -- The cash or bank ledger the money moves through.
    payment_ledger_id BIGINT NOT NULL,
    payment_method_id BIGINT NOT NULL,
    payment_date DATE NOT NULL,
    reference_id VARCHAR,
    reference_date DATE,
    clearance_date DATE,
    amount DECIMAL(24, 6) NOT NULL,
    writeoff DECIMAL(24, 6) NOT NULL,
    docstatus INTEGER NOT NULL DEFAULT 0 CHECK (docstatus IN (0, 1, 2)),
    voucher_id BIGINT,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS payment_allocations (
    payment_id BIGINT NOT NULL,
    idx INTEGER NOT NULL,
    invoice_id BIGINT NOT NULL,
    amount DECIMAL(24, 6) NOT NULL,
    PRIMARY KEY (payment_id, idx)
);

-- Invoice taxes the payment moves from where they were booked to where they are
-- paid, in proportion to what it settles.
CREATE TABLE IF NOT EXISTS payment_taxes (
    payment_id BIGINT NOT NULL,
    idx INTEGER NOT NULL,
    ledger_id BIGINT NOT NULL,
    from_ledger_id BIGINT NOT NULL,
    amount DECIMAL(24, 6) NOT NULL,
    PRIMARY KEY (payment_id, idx)
);

-- Frappe Books' Enable Partial Payment: off, so a payment settles an invoice in full.
ALTER TABLE accounting_settings ADD COLUMN enable_partial_payment BOOLEAN DEFAULT FALSE;
