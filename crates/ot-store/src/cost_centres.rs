// Derived from ERPNext (GPL-3.0) erpnext/accounts/doctype/cost_center/cost_center.py
// and erpnext/accounts/doctype/accounting_dimension @886ab6a, modified: one company,
// no nested-set columns, postings name a centre by its Tally category and centre,
// and a dimension is a list of values rather than a link to another DocType.

//! Cost centres and accounting dimensions (roadmap step 1.9c).

use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};

use crate::store::{Store, StoreError, required_text, validated_text};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CostCentre {
    pub id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    pub is_group: bool,
    pub number: Option<String>,
    pub disabled: bool,
    /// Whether postings are allocated to this centre.
    pub used: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CostCentreInput {
    pub name: String,
    /// Required for every centre but the root.
    #[serde(default)]
    pub parent_id: Option<i64>,
    #[serde(default)]
    pub is_group: bool,
    #[serde(default)]
    pub number: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DimensionValue {
    pub id: i64,
    pub name: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountingDimension {
    pub id: i64,
    pub name: String,
    pub disabled: bool,
    pub values: Vec<DimensionValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NameInput {
    pub name: String,
}

fn invalid(text: impl Into<String>) -> StoreError {
    StoreError::Invalid(text.into())
}

const SELECT: &str = "
    SELECT c.id, c.name, c.parent_id, c.is_group, c.number, c.disabled,
           EXISTS (SELECT 1 FROM cost_allocations a
                   WHERE c.allocation_centre IS NOT NULL
                     AND lower(a.category) = c.allocation_category
                     AND lower(a.centre) = c.allocation_centre)
    FROM cost_centres c";

fn read(row: &duckdb::Row<'_>) -> duckdb::Result<CostCentre> {
    Ok(CostCentre {
        id: row.get(0)?,
        name: row.get(1)?,
        parent_id: row.get(2)?,
        is_group: row.get(3)?,
        number: row.get(4)?,
        disabled: row.get(5)?,
        used: row.get(6)?,
    })
}

fn get(conn: &Connection, id: i64) -> Result<CostCentre, StoreError> {
    conn.query_row(&format!("{SELECT} WHERE c.id = ?"), params![id], read)
        .optional()?
        .ok_or_else(|| StoreError::Missing("Cost centre not found.".into()))
}

fn all(conn: &Connection) -> Result<Vec<CostCentre>, StoreError> {
    let mut statement = conn.prepare(&format!("{SELECT} ORDER BY c.name_key"))?;
    let rows = statement
        .query_map([], read)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn name_taken(conn: &Connection, name: &str, except: Option<i64>) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) > 0 FROM cost_centres WHERE name_key = ? AND id <> ?",
        params![name.trim().to_lowercase(), except.unwrap_or(-1)],
        |row| row.get(0),
    )?)
}

fn has_children(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) > 0 FROM cost_centres WHERE parent_id = ?",
        params![id],
        |row| row.get(0),
    )?)
}

/// ERPNext's validate_mandatory and validate_parent_cost_center: every centre but
/// the root has a parent, and the parent is a group. A centre cannot move under
/// itself or its own descendants.
fn check_parent(
    conn: &Connection,
    parent_id: Option<i64>,
    moving: Option<i64>,
) -> Result<(), StoreError> {
    let Some(parent_id) = parent_id else {
        return Err(invalid("Please enter parent cost center."));
    };
    let parent =
        get(conn, parent_id).map_err(|_| invalid("Choose an existing parent cost centre."))?;
    if !parent.is_group {
        return Err(invalid(format!(
            "{} is not a group node. Please select a group node as parent cost center.",
            parent.name
        )));
    }
    if let Some(moving) = moving {
        let centres = all(conn)?;
        let mut at = Some(parent_id);
        while let Some(id) = at {
            if id == moving {
                return Err(invalid("A cost centre cannot be placed under itself."));
            }
            at = centres
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.parent_id);
        }
    }
    Ok(())
}

/// Names the root cost centre after the company, unless a centre already has that
/// name.
pub(crate) fn rename_root(conn: &Connection, company: &str) -> Result<(), StoreError> {
    if name_taken(conn, company, None)? {
        return Ok(());
    }
    conn.execute(
        "UPDATE cost_centres SET name = ?, name_key = ? WHERE parent_id IS NULL",
        params![company, company.to_lowercase()],
    )?;
    Ok(())
}

/// Adds the cost categories and centres that postings name but the tree lacks: each
/// category as a group under the root and each centre in its category's group, as
/// the migration did for books that had them already.
pub(crate) fn sync_from_allocations(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "INSERT INTO cost_centres (name, name_key, parent_id, is_group)
         SELECT MIN(a.category), lower(MIN(a.category)),
                (SELECT id FROM cost_centres WHERE parent_id IS NULL), TRUE
         FROM cost_allocations a
         GROUP BY lower(a.category)
         HAVING lower(MIN(a.category)) NOT IN (SELECT name_key FROM cost_centres);

         INSERT INTO cost_centres (name, name_key, parent_id, is_group, allocation_category, allocation_centre)
         SELECT CASE WHEN shared THEN centre || ' (' || category || ')' ELSE centre END,
                lower(CASE WHEN shared THEN centre || ' (' || category || ')' ELSE centre END),
                (SELECT g.id FROM cost_centres g WHERE g.is_group AND g.name_key = lower(category)),
                FALSE, lower(category), lower(centre)
         FROM (
             SELECT category, centre,
                    lower(centre) IN (SELECT name_key FROM cost_centres) AS shared
             FROM (SELECT MIN(category) AS category, MIN(centre) AS centre
                   FROM cost_allocations GROUP BY lower(category), lower(centre)) pairs
             WHERE NOT EXISTS (SELECT 1 FROM cost_centres c
                               WHERE c.allocation_category = lower(pairs.category)
                                 AND c.allocation_centre = lower(pairs.centre))
         ) named
         WHERE lower(CASE WHEN shared THEN centre || ' (' || category || ')' ELSE centre END)
               NOT IN (SELECT name_key FROM cost_centres);",
    )?;
    Ok(())
}

fn find_by_name(conn: &Connection, name: &str) -> Result<Option<CostCentre>, StoreError> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM cost_centres WHERE name_key = ?",
            params![name.trim().to_lowercase()],
            |row| row.get(0),
        )
        .optional()?;
    id.map(|id| get(conn, id)).transpose()
}

fn insert(
    conn: &Connection,
    name: &str,
    parent: i64,
    is_group: bool,
    keys: Option<(String, String)>,
) -> Result<i64, StoreError> {
    let (category, centre) = keys.unzip();
    Ok(conn.query_row(
        "INSERT INTO cost_centres (name, name_key, parent_id, is_group, allocation_category, allocation_centre)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
        params![name, name.to_lowercase(), parent, is_group, category, centre],
        |row| row.get(0),
    )?)
}

/// Places a Tally cost centre master in the tree: under its parent centre (made a
/// group if it is an unused centre), else under its category's group (added if
/// missing), else under the root. Postings name it by its category and name. Returns
/// false when a centre of that name exists already.
pub(crate) fn place_imported_centre(
    conn: &Connection,
    name: &str,
    parent: Option<&str>,
    category: Option<&str>,
) -> Result<bool, StoreError> {
    let name = required_text(name, "Cost centre name", 140)?;
    if find_by_name(conn, name)?.is_some() {
        return Ok(false);
    }
    let root = conn
        .query_row(
            "SELECT id FROM cost_centres WHERE parent_id IS NULL",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .ok_or(StoreError::Unavailable)?;
    let category = category.map(str::trim).filter(|c| !c.is_empty());
    let category_group = match category {
        Some(category) => Some(match find_by_name(conn, category)? {
            Some(group) if group.is_group => group.id,
            Some(_) => root,
            None => insert(conn, category, root, true, None)?,
        }),
        None => None,
    };
    let mut parent_id = category_group.unwrap_or(root);
    if let Some(parent) = parent.map(str::trim).filter(|p| !p.is_empty())
        && let Some(found) = find_by_name(conn, parent)?
    {
        if found.is_group {
            parent_id = found.id;
        } else if !found.used {
            conn.execute(
                "UPDATE cost_centres SET is_group = TRUE, allocation_category = NULL, allocation_centre = NULL WHERE id = ?",
                params![found.id],
            )?;
            parent_id = found.id;
        }
    }
    let keys = category.map(|c| (c.to_lowercase(), name.to_lowercase()));
    insert(conn, name, parent_id, false, keys)?;
    Ok(true)
}

impl Store {
    pub fn cost_centres(&self) -> Result<Vec<CostCentre>, StoreError> {
        all(&self.connection)
    }

    pub fn add_cost_centre(&mut self, input: CostCentreInput) -> Result<CostCentre, StoreError> {
        let name = required_text(&input.name, "the cost centre name", 140)?.to_owned();
        let number = validated_text(input.number.as_deref().unwrap_or(""), "Number", 40)?;
        let tx = self.connection.transaction()?;
        check_parent(&tx, input.parent_id, None)?;
        if name_taken(&tx, &name, None)? {
            return Err(StoreError::Conflict(format!(
                "A cost centre named {name} already exists."
            )));
        }
        let parent = get(&tx, input.parent_id.unwrap_or_default())?;
        let (category, centre) = if input.is_group {
            (None, None)
        } else {
            (Some(parent.name.to_lowercase()), Some(name.to_lowercase()))
        };
        let id: i64 = tx.query_row(
            "INSERT INTO cost_centres (name, name_key, parent_id, is_group, number, disabled,
                 allocation_category, allocation_centre)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
            params![
                name,
                name.to_lowercase(),
                input.parent_id,
                input.is_group,
                (!number.is_empty()).then_some(number),
                input.disabled,
                category,
                centre
            ],
            |row| row.get(0),
        )?;
        let saved = get(&tx, id)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Changes a centre. As ERPNext's validate_changes: a group with children cannot
    /// become a ledger, and a centre with postings cannot become a group. A centre
    /// with postings keeps its name and place, since postings name it.
    pub fn update_cost_centre(
        &mut self,
        id: i64,
        input: CostCentreInput,
    ) -> Result<CostCentre, StoreError> {
        let name = required_text(&input.name, "the cost centre name", 140)?.to_owned();
        let number = validated_text(input.number.as_deref().unwrap_or(""), "Number", 40)?;
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        if current.parent_id.is_none() {
            if input.parent_id.is_some() {
                return Err(invalid("Root cannot have a parent cost center."));
            }
            if !input.is_group {
                return Err(invalid("The root cost centre stays a group."));
            }
        } else {
            check_parent(&tx, input.parent_id, Some(id))?;
        }
        if current.is_group && !input.is_group && has_children(&tx, id)? {
            return Err(invalid(
                "Cannot convert Cost Center to ledger as it has child nodes.",
            ));
        }
        if current.used {
            if input.is_group {
                return Err(invalid(
                    "Cost Center with existing transactions can not be converted to group.",
                ));
            }
            if name != current.name || input.parent_id != current.parent_id {
                return Err(invalid(format!(
                    "Postings are allocated to {}, so it keeps its name and group.",
                    current.name
                )));
            }
        }
        if name_taken(&tx, &name, Some(id))? {
            return Err(StoreError::Conflict(format!(
                "A cost centre named {name} already exists."
            )));
        }
        // An unused centre matches postings by its current group and name.
        let (category, centre) = if input.is_group || current.used {
            (None, None)
        } else {
            let parent = get(&tx, input.parent_id.unwrap_or_default())?;
            (Some(parent.name.to_lowercase()), Some(name.to_lowercase()))
        };
        tx.execute(
            "UPDATE cost_centres SET name = ?, name_key = ?, parent_id = ?, is_group = ?, number = ?,
                 disabled = ?,
                 allocation_category = CASE WHEN ? THEN allocation_category ELSE ? END,
                 allocation_centre = CASE WHEN ? THEN allocation_centre ELSE ? END
             WHERE id = ?",
            params![
                name,
                name.to_lowercase(),
                input.parent_id,
                input.is_group,
                (!number.is_empty()).then_some(number),
                input.disabled,
                current.used,
                category,
                current.used,
                centre,
                id
            ],
        )?;
        let saved = get(&tx, id)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Deletes a centre with no children and no postings. The root stays.
    pub fn delete_cost_centre(&mut self, id: i64) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        if current.parent_id.is_none() {
            return Err(invalid("The root cost centre cannot be deleted."));
        }
        if has_children(&tx, id)? {
            return Err(invalid(format!(
                "{} has cost centres under it; move or delete them first.",
                current.name
            )));
        }
        if current.used {
            return Err(invalid(format!(
                "Postings are allocated to {}, so it cannot be deleted.",
                current.name
            )));
        }
        tx.execute("DELETE FROM cost_centres WHERE id = ?", params![id])?;
        tx.commit()?;
        Ok(())
    }

    // -------------------------------------------------------------- dimensions

    pub fn accounting_dimensions(&self) -> Result<Vec<AccountingDimension>, StoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, disabled FROM accounting_dimensions ORDER BY name_key")?;
        let mut dimensions = statement
            .query_map([], |row| {
                Ok(AccountingDimension {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    disabled: row.get(2)?,
                    values: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut values = self.connection.prepare(
            "SELECT id, name, disabled FROM dimension_values WHERE dimension_id = ? ORDER BY name_key",
        )?;
        for dimension in &mut dimensions {
            dimension.values = values
                .query_map(params![dimension.id], |row| {
                    Ok(DimensionValue {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        disabled: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
        }
        Ok(dimensions)
    }

    fn dimension(&self, id: i64) -> Result<AccountingDimension, StoreError> {
        self.accounting_dimensions()?
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| StoreError::Missing("Accounting dimension not found.".into()))
    }

    pub fn add_accounting_dimension(
        &mut self,
        input: NameInput,
    ) -> Result<AccountingDimension, StoreError> {
        let name = required_text(&input.name, "the dimension name", 100)?.to_owned();
        if name.eq_ignore_ascii_case("cost centre") || name.eq_ignore_ascii_case("cost center") {
            return Err(invalid("Cost centres are already a dimension."));
        }
        let exists: bool = self.connection.query_row(
            "SELECT COUNT(*) > 0 FROM accounting_dimensions WHERE name_key = ?",
            params![name.to_lowercase()],
            |row| row.get(0),
        )?;
        if exists {
            return Err(StoreError::Conflict(format!(
                "A dimension named {name} already exists."
            )));
        }
        let id: i64 = self.connection.query_row(
            "INSERT INTO accounting_dimensions (name, name_key) VALUES (?, ?) RETURNING id",
            params![name, name.to_lowercase()],
            |row| row.get(0),
        )?;
        self.dimension(id)
    }

    pub fn delete_accounting_dimension(&mut self, id: i64) -> Result<(), StoreError> {
        self.dimension(id)?;
        let tx = self.connection.transaction()?;
        tx.execute(
            "DELETE FROM dimension_values WHERE dimension_id = ?",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM accounting_dimensions WHERE id = ?",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_dimension_value(
        &mut self,
        dimension_id: i64,
        input: NameInput,
    ) -> Result<AccountingDimension, StoreError> {
        let dimension = self.dimension(dimension_id)?;
        let name = required_text(&input.name, "the value", 140)?.to_owned();
        if dimension
            .values
            .iter()
            .any(|v| v.name.eq_ignore_ascii_case(&name))
        {
            return Err(StoreError::Conflict(format!(
                "{} already has the value {name}.",
                dimension.name
            )));
        }
        self.connection.execute(
            "INSERT INTO dimension_values (dimension_id, name, name_key) VALUES (?, ?, ?)",
            params![dimension_id, name, name.to_lowercase()],
        )?;
        self.dimension(dimension_id)
    }

    pub fn delete_dimension_value(&mut self, value_id: i64) -> Result<(), StoreError> {
        let deleted = self.connection.execute(
            "DELETE FROM dimension_values WHERE id = ?",
            params![value_id],
        )?;
        if deleted == 0 {
            return Err(StoreError::Missing("Dimension value not found.".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .name_company(
                serde_json::from_value(serde_json::json!({"name": "Shree Traders"})).unwrap(),
            )
            .unwrap();
        store
    }

    fn root(store: &Store) -> CostCentre {
        store
            .cost_centres()
            .unwrap()
            .into_iter()
            .find(|c| c.parent_id.is_none())
            .unwrap()
    }

    fn centre(name: &str, parent: i64, group: bool) -> CostCentreInput {
        CostCentreInput {
            name: name.into(),
            parent_id: Some(parent),
            is_group: group,
            ..Default::default()
        }
    }

    // Ported from erpnext test_cost_center_creation_against_child_node.
    #[test]
    fn centres_go_under_groups_only() {
        let mut store = store();
        let root = root(&store);
        assert!(root.is_group);
        let branches = store
            .add_cost_centre(centre("Branches", root.id, true))
            .unwrap();
        let surat = store
            .add_cost_centre(centre("Surat", branches.id, false))
            .unwrap();
        match store.add_cost_centre(centre("Surat Shop", surat.id, false)) {
            Err(StoreError::Invalid(text)) => assert!(text.contains("not a group node"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            store.add_cost_centre(CostCentreInput {
                name: "Orphan".into(),
                ..Default::default()
            }),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.add_cost_centre(centre("surat", branches.id, false)),
            Err(StoreError::Conflict(_))
        ));
    }

    // Ported from erpnext test_cost_center_save_restrictions.
    #[test]
    fn groups_with_children_stay_groups_and_no_cycles() {
        let mut store = store();
        let root = root(&store);
        let branches = store
            .add_cost_centre(centre("Branches", root.id, true))
            .unwrap();
        let west = store
            .add_cost_centre(centre("West", branches.id, true))
            .unwrap();
        store
            .add_cost_centre(centre("Surat", west.id, false))
            .unwrap();
        match store.update_cost_centre(branches.id, centre("Branches", root.id, false)) {
            Err(StoreError::Invalid(text)) => assert!(text.contains("child nodes"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            store.update_cost_centre(branches.id, centre("Branches", west.id, true)),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.delete_cost_centre(branches.id),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.delete_cost_centre(root.id),
            Err(StoreError::Invalid(_))
        ));
        let renamed = store
            .update_cost_centre(west.id, centre("West Zone", branches.id, true))
            .unwrap();
        assert_eq!(renamed.name, "West Zone");
    }

    #[test]
    fn centres_named_by_postings_join_the_tree_and_stay_put() {
        let mut store = store();
        let expense = store
            .add_ledger(
                serde_json::from_value(serde_json::json!({"name": "Expense", "kind": "general"}))
                    .unwrap(),
            )
            .unwrap()
            .id;
        let payment: crate::NewVoucher = serde_json::from_value(serde_json::json!({
            "kind": "payment", "request_id": "29daeb83-d7be-4576-aca0-000000000001",
            "date": "2025-09-03",
            "postings": [
                {"ledger_id": expense, "amount": "10.00", "side": "debit", "allocations": [
                    {"category": "Programme", "centre": "Clinic", "amount": "10.00"},
                    {"category": "Region", "centre": "West", "amount": "10.00"},
                    {"category": "Projects", "centre": "Region", "amount": "10.00"}
                ]},
                {"ledger_id": 2, "amount": "10.00", "side": "credit"}
            ]
        }))
        .unwrap();
        store.add_voucher(payment).unwrap();
        let centres = store.cost_centres().unwrap();
        let find = |name: &str| centres.iter().find(|c| c.name == name).cloned();
        let programme = find("Programme").unwrap();
        assert!(programme.is_group);
        assert_eq!(programme.parent_id, Some(root(&store).id));
        let clinic = find("Clinic").unwrap();
        assert_eq!(clinic.parent_id, Some(programme.id));
        assert!(clinic.used && !programme.used);
        // "Region" is a group's name, so the Projects centre is told apart.
        assert!(find("Region (Projects)").unwrap().used);

        assert!(matches!(
            store.update_cost_centre(clinic.id, centre("Health Clinic", programme.id, false)),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.update_cost_centre(clinic.id, centre("Clinic", programme.id, true)),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.delete_cost_centre(clinic.id),
            Err(StoreError::Invalid(_))
        ));
        // A number and disabling are fine.
        let mut numbered = centre("Clinic", programme.id, false);
        numbered.number = Some("110".into());
        assert_eq!(
            store
                .update_cost_centre(clinic.id, numbered)
                .unwrap()
                .number
                .as_deref(),
            Some("110")
        );
        // Renaming the company renames the root.
        store
            .name_company(
                serde_json::from_value(serde_json::json!({"name": "Shree Traders Pvt Ltd"}))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(root(&store).name, "Shree Traders Pvt Ltd");
    }

    #[test]
    fn dimensions_hold_unique_values() {
        let mut store = store();
        let branch = store
            .add_accounting_dimension(NameInput {
                name: "Branch".into(),
            })
            .unwrap();
        assert!(matches!(
            store.add_accounting_dimension(NameInput {
                name: "branch".into()
            }),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.add_accounting_dimension(NameInput {
                name: "Cost Centre".into()
            }),
            Err(StoreError::Invalid(_))
        ));
        let with_values = store
            .add_dimension_value(
                branch.id,
                NameInput {
                    name: "Surat".into(),
                },
            )
            .unwrap();
        store
            .add_dimension_value(
                branch.id,
                NameInput {
                    name: "Pune".into(),
                },
            )
            .unwrap();
        assert!(matches!(
            store.add_dimension_value(
                branch.id,
                NameInput {
                    name: "SURAT".into()
                }
            ),
            Err(StoreError::Conflict(_))
        ));
        let value = with_values.values[0].id;
        store.delete_dimension_value(value).unwrap();
        assert_eq!(store.accounting_dimensions().unwrap()[0].values.len(), 1);
        store.delete_accounting_dimension(branch.id).unwrap();
        assert!(store.accounting_dimensions().unwrap().is_empty());
    }
}
