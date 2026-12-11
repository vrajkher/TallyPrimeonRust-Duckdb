-- Invoice returns (roadmap step 2.7), as Frappe Books' return_against: a credit note
-- or debit note is an invoice of the same kind with negative quantities.
ALTER TABLE invoices ADD COLUMN return_against BIGINT;
ALTER TABLE invoices ADD COLUMN is_returned BOOLEAN DEFAULT FALSE;
ALTER TABLE invoices ADD COLUMN is_fully_returned BOOLEAN DEFAULT FALSE;
ALTER TABLE accounting_settings ADD COLUMN enable_invoice_returns BOOLEAN DEFAULT FALSE;
