-- Cost centres as a tree, as ERPNext's Cost Center DocType, and accounting
-- dimensions (e.g. Branch, Project) with their values. Postings name a centre by
-- its Tally cost category and centre, as text; a centre keeps the keys it matches
-- in allocation_category and allocation_centre. Portable SQL.
CREATE SEQUENCE IF NOT EXISTS cost_centre_ids START 1;
CREATE TABLE IF NOT EXISTS cost_centres (
    id BIGINT PRIMARY KEY DEFAULT nextval('cost_centre_ids'),
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL UNIQUE,
    -- Empty only for the root, which is named after the company.
    parent_id BIGINT,
    is_group BOOLEAN NOT NULL DEFAULT FALSE,
    number VARCHAR,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    allocation_category VARCHAR,
    allocation_centre VARCHAR
);

-- The root, named after the company.
INSERT INTO cost_centres (name, name_key, is_group)
SELECT company_name, lower(company_name), TRUE FROM book_settings WHERE id = 1;

-- Each cost category used by postings becomes a group under the root.
INSERT INTO cost_centres (name, name_key, parent_id, is_group)
SELECT MIN(a.category), lower(MIN(a.category)),
       (SELECT id FROM cost_centres WHERE parent_id IS NULL), TRUE
FROM cost_allocations a
GROUP BY lower(a.category)
HAVING lower(MIN(a.category)) NOT IN (SELECT name_key FROM cost_centres);

-- Each centre becomes a centre in its category's group. A centre name used in two
-- categories, or equal to a group's name, is told apart by its category.
INSERT INTO cost_centres (name, name_key, parent_id, is_group, allocation_category, allocation_centre)
SELECT
    CASE WHEN shared THEN centre || ' (' || category || ')' ELSE centre END,
    lower(CASE WHEN shared THEN centre || ' (' || category || ')' ELSE centre END),
    (SELECT g.id FROM cost_centres g WHERE g.is_group AND g.name_key = lower(category)),
    FALSE,
    lower(category),
    lower(centre)
FROM (
    SELECT category, centre,
           COUNT(*) OVER (PARTITION BY lower(centre)) > 1
           OR lower(centre) IN (SELECT name_key FROM cost_centres) AS shared
    FROM (
        SELECT MIN(category) AS category, MIN(centre) AS centre
        FROM cost_allocations
        GROUP BY lower(category), lower(centre)
    ) pairs
) named;

CREATE SEQUENCE IF NOT EXISTS dimension_ids START 1;
CREATE TABLE IF NOT EXISTS accounting_dimensions (
    id BIGINT PRIMARY KEY DEFAULT nextval('dimension_ids'),
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL UNIQUE,
    disabled BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE SEQUENCE IF NOT EXISTS dimension_value_ids START 1;
CREATE TABLE IF NOT EXISTS dimension_values (
    id BIGINT PRIMARY KEY DEFAULT nextval('dimension_value_ids'),
    dimension_id BIGINT NOT NULL,
    name VARCHAR NOT NULL,
    name_key VARCHAR NOT NULL,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    UNIQUE (dimension_id, name_key)
);
