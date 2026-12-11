-- Fiscal years and accounting periods, as ERPNext's Fiscal Year and Accounting
-- Period DocTypes for one company. A closed period refuses postings dated inside
-- it, alongside the book's closed-through date. Portable SQL.
CREATE SEQUENCE IF NOT EXISTS fiscal_year_ids START 1;
CREATE TABLE IF NOT EXISTS fiscal_years (
    id BIGINT PRIMARY KEY DEFAULT nextval('fiscal_year_ids'),
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL UNIQUE,
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    is_short_year BOOLEAN NOT NULL DEFAULT FALSE,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    CHECK (start_date <= end_date)
);

CREATE SEQUENCE IF NOT EXISTS accounting_period_ids START 1;
CREATE TABLE IF NOT EXISTS accounting_periods (
    id BIGINT PRIMARY KEY DEFAULT nextval('accounting_period_ids'),
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL UNIQUE,
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    closed BOOLEAN NOT NULL DEFAULT FALSE,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    CHECK (start_date <= end_date)
);

-- A company set up before this migration gets its fiscal year from the settings.
INSERT INTO fiscal_years (name, name_key, start_date, end_date, is_short_year)
SELECT
    CASE WHEN EXTRACT(YEAR FROM fiscal_year_start) = EXTRACT(YEAR FROM fiscal_year_end)
         THEN CAST(EXTRACT(YEAR FROM fiscal_year_start) AS VARCHAR)
         ELSE CAST(EXTRACT(YEAR FROM fiscal_year_start) AS VARCHAR) || '-'
              || CAST(EXTRACT(YEAR FROM fiscal_year_end) AS VARCHAR) END,
    CASE WHEN EXTRACT(YEAR FROM fiscal_year_start) = EXTRACT(YEAR FROM fiscal_year_end)
         THEN CAST(EXTRACT(YEAR FROM fiscal_year_start) AS VARCHAR)
         ELSE CAST(EXTRACT(YEAR FROM fiscal_year_start) AS VARCHAR) || '-'
              || CAST(EXTRACT(YEAR FROM fiscal_year_end) AS VARCHAR) END,
    fiscal_year_start,
    fiscal_year_end,
    fiscal_year_end + INTERVAL '1' DAY < fiscal_year_start + INTERVAL '1' YEAR
FROM accounting_settings
WHERE fiscal_year_start IS NOT NULL AND fiscal_year_end IS NOT NULL;
