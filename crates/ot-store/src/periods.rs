// Derived from ERPNext (GPL-3.0) erpnext/accounts/doctype/fiscal_year/fiscal_year.py
// and erpnext/accounts/doctype/accounting_period/accounting_period.py @886ab6a,
// modified: one company; a closed period closes every kind of posting rather than a
// list of document types; future periods may be created but only closed once ended.

//! Fiscal years and accounting periods in the book (roadmap step 1.9b).

use chrono::NaiveDate;
use duckdb::{Connection, OptionalExt, Transaction, params};
use ot_core::periods::{fiscal_year_name, monthly_periods, overlaps, validate_fiscal_year};
use serde::{Deserialize, Serialize};

use crate::store::{Store, StoreError, required_text, validated_date};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FiscalYear {
    pub id: i64,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub is_short_year: bool,
    pub disabled: bool,
}

/// `POST /api/v1/fiscal-years`. The name defaults to ERPNext's, e.g. "2026-2027".
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FiscalYearInput {
    #[serde(default)]
    pub name: Option<String>,
    pub start_date: String,
    pub end_date: String,
    #[serde(default)]
    pub is_short_year: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountingPeriod {
    pub id: i64,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub closed: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AccountingPeriodInput {
    pub name: String,
    pub start_date: String,
    pub end_date: String,
}

fn invalid(text: impl Into<String>) -> StoreError {
    StoreError::Invalid(text.into())
}

fn date(text: &str) -> Result<NaiveDate, StoreError> {
    let text = validated_date(text.trim())?;
    NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| invalid("Enter a valid date."))
}

fn name_taken(
    conn: &Connection,
    table: &str,
    name: &str,
    except: Option<i64>,
) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        &format!("SELECT COUNT(*) > 0 FROM {table} WHERE name_key = ? AND id <> ?"),
        params![name.trim().to_lowercase(), except.unwrap_or(-1)],
        |row| row.get(0),
    )?)
}

fn read_years(conn: &Connection, only: Option<i64>) -> Result<Vec<FiscalYear>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT id, name, CAST(start_date AS VARCHAR), CAST(end_date AS VARCHAR), is_short_year, disabled
         FROM fiscal_years WHERE (CAST(? AS BIGINT) IS NULL OR id = ?) ORDER BY start_date",
    )?;
    let rows = statement
        .query_map(params![only, only], |row| {
            Ok(FiscalYear {
                id: row.get(0)?,
                name: row.get(1)?,
                start_date: row.get(2)?,
                end_date: row.get(3)?,
                is_short_year: row.get(4)?,
                disabled: row.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn read_periods(conn: &Connection, only: Option<i64>) -> Result<Vec<AccountingPeriod>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT id, name, CAST(start_date AS VARCHAR), CAST(end_date AS VARCHAR), closed, disabled
         FROM accounting_periods WHERE (CAST(? AS BIGINT) IS NULL OR id = ?) ORDER BY start_date",
    )?;
    let rows = statement
        .query_map(params![only, only], |row| {
            Ok(AccountingPeriod {
                id: row.get(0)?,
                name: row.get(1)?,
                start_date: row.get(2)?,
                end_date: row.get(3)?,
                closed: row.get(4)?,
                disabled: row.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn period(conn: &Connection, id: i64) -> Result<AccountingPeriod, StoreError> {
    read_periods(conn, Some(id))?
        .pop()
        .ok_or_else(|| StoreError::Missing("Accounting period not found.".into()))
}

/// ERPNext's validate_overlap for fiscal years.
fn check_year_overlap(
    conn: &Connection,
    range: (NaiveDate, NaiveDate),
    except: Option<i64>,
) -> Result<(), StoreError> {
    for year in read_years(conn, None)? {
        if Some(year.id) == except {
            continue;
        }
        let other = (date(&year.start_date)?, date(&year.end_date)?);
        if overlaps(range, other) {
            return Err(StoreError::Conflict(format!(
                "Year start date or end date is overlapping with {}.",
                year.name
            )));
        }
    }
    Ok(())
}

/// ERPNext's validate_overlap for accounting periods.
fn check_period_overlap(
    conn: &Connection,
    range: (NaiveDate, NaiveDate),
) -> Result<(), StoreError> {
    for existing in read_periods(conn, None)? {
        let other = (date(&existing.start_date)?, date(&existing.end_date)?);
        if overlaps(range, other) {
            return Err(StoreError::Conflict(format!(
                "Accounting Period overlaps with {}.",
                existing.name
            )));
        }
    }
    Ok(())
}

fn insert_period(
    tx: &Transaction<'_>,
    name: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<i64, StoreError> {
    if name_taken(tx, "accounting_periods", name, None)? {
        return Err(StoreError::Conflict(format!(
            "An accounting period named {name} already exists."
        )));
    }
    check_period_overlap(tx, (start, end))?;
    Ok(tx.query_row(
        "INSERT INTO accounting_periods (name, name_key, start_date, end_date)
         VALUES (?, ?, CAST(? AS DATE), CAST(? AS DATE)) RETURNING id",
        params![
            name,
            name.to_lowercase(),
            start.to_string(),
            end.to_string()
        ],
        |row| row.get(0),
    )?)
}

/// Records a fiscal year inside `tx`, e.g. from the setup wizard. Keeps an existing
/// year with the same dates.
pub(crate) fn ensure_fiscal_year(
    tx: &Transaction<'_>,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM fiscal_years WHERE start_date = CAST(? AS DATE) AND end_date = CAST(? AS DATE)",
        params![start.to_string(), end.to_string()],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let name = fiscal_year_name(start, end);
    let short = validate_fiscal_year(start, end, false).is_err();
    check_year_overlap(tx, (start, end), None)?;
    tx.execute(
        "INSERT INTO fiscal_years (name, name_key, start_date, end_date, is_short_year)
         VALUES (?, ?, CAST(? AS DATE), CAST(? AS DATE), ?)",
        params![
            name,
            name.to_lowercase(),
            start.to_string(),
            end.to_string(),
            short
        ],
    )?;
    Ok(())
}

impl Store {
    pub fn fiscal_years(&self) -> Result<Vec<FiscalYear>, StoreError> {
        read_years(&self.connection, None)
    }

    pub fn add_fiscal_year(&mut self, input: FiscalYearInput) -> Result<FiscalYear, StoreError> {
        let (start, end) = (date(&input.start_date)?, date(&input.end_date)?);
        validate_fiscal_year(start, end, input.is_short_year)
            .map_err(|e| invalid(e.to_string()))?;
        let name = match input.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => {
                required_text(name, "the fiscal year name", 40)?.to_owned()
            }
            _ => fiscal_year_name(start, end),
        };
        let tx = self.connection.transaction()?;
        if name_taken(&tx, "fiscal_years", &name, None)? {
            return Err(StoreError::Conflict(format!(
                "A fiscal year named {name} already exists."
            )));
        }
        check_year_overlap(&tx, (start, end), None)?;
        let id: i64 = tx.query_row(
            "INSERT INTO fiscal_years (name, name_key, start_date, end_date, is_short_year, disabled)
             VALUES (?, ?, CAST(? AS DATE), CAST(? AS DATE), ?, ?) RETURNING id",
            params![
                name,
                name.to_lowercase(),
                start.to_string(),
                end.to_string(),
                input.is_short_year,
                input.disabled
            ],
            |row| row.get(0),
        )?;
        let saved = read_years(&tx, Some(id))?
            .pop()
            .ok_or(StoreError::Unavailable)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Adds the year after the latest one, as ERPNext's auto_create_fiscal_year does.
    pub fn add_next_fiscal_year(&mut self) -> Result<FiscalYear, StoreError> {
        let latest = self
            .fiscal_years()?
            .into_iter()
            .max_by(|a, b| a.end_date.cmp(&b.end_date))
            .ok_or_else(|| invalid("Add a first fiscal year before adding the next one."))?;
        let start = date(&latest.end_date)?
            .succ_opt()
            .ok_or_else(|| invalid("The fiscal year cannot be extended."))?;
        let end = ot_core::periods::one_year_end(start);
        self.add_fiscal_year(FiscalYearInput {
            name: None,
            start_date: start.to_string(),
            end_date: end.to_string(),
            is_short_year: false,
            disabled: false,
        })
    }

    pub fn delete_fiscal_year(&mut self, id: i64) -> Result<(), StoreError> {
        let deleted = self
            .connection
            .execute("DELETE FROM fiscal_years WHERE id = ?", params![id])?;
        if deleted == 0 {
            return Err(StoreError::Missing("Fiscal year not found.".into()));
        }
        Ok(())
    }

    pub fn accounting_periods(&self) -> Result<Vec<AccountingPeriod>, StoreError> {
        read_periods(&self.connection, None)
    }

    pub fn add_accounting_period(
        &mut self,
        input: AccountingPeriodInput,
    ) -> Result<AccountingPeriod, StoreError> {
        let name = required_text(&input.name, "the period name", 140)?.to_owned();
        let (start, end) = (date(&input.start_date)?, date(&input.end_date)?);
        if start > end {
            return Err(invalid("Start Date cannot be after End Date."));
        }
        let tx = self.connection.transaction()?;
        let id = insert_period(&tx, &name, start, end)?;
        let saved = period(&tx, id)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Adds a period for each month of a fiscal year that has none yet.
    pub fn add_monthly_periods(
        &mut self,
        fiscal_year_id: i64,
    ) -> Result<Vec<AccountingPeriod>, StoreError> {
        let year = read_years(&self.connection, Some(fiscal_year_id))?
            .pop()
            .ok_or_else(|| StoreError::Missing("Fiscal year not found.".into()))?;
        let tx = self.connection.transaction()?;
        let mut added = Vec::new();
        for (name, start, end) in monthly_periods(date(&year.start_date)?, date(&year.end_date)?) {
            let free = check_period_overlap(&tx, (start, end)).is_ok()
                && !name_taken(&tx, "accounting_periods", &name, None)?;
            if free {
                added.push(insert_period(&tx, &name, start, end)?);
            }
        }
        let saved = added
            .into_iter()
            .map(|id| period(&tx, id))
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit()?;
        Ok(saved)
    }

    /// Closes a period, refusing postings dated inside it. A period that has not ended
    /// by `today` cannot be closed, as ERPNext refuses periods ending in the future.
    pub fn close_accounting_period(
        &mut self,
        id: i64,
        today: NaiveDate,
    ) -> Result<AccountingPeriod, StoreError> {
        let current = period(&self.connection, id)?;
        if date(&current.end_date)? > today {
            return Err(invalid(format!(
                "{} ends on {}, after today, so it cannot be closed yet.",
                current.name, current.end_date
            )));
        }
        self.connection.execute(
            "UPDATE accounting_periods SET closed = TRUE WHERE id = ?",
            params![id],
        )?;
        period(&self.connection, id)
    }

    pub fn reopen_accounting_period(&mut self, id: i64) -> Result<AccountingPeriod, StoreError> {
        period(&self.connection, id)?;
        self.connection.execute(
            "UPDATE accounting_periods SET closed = FALSE WHERE id = ?",
            params![id],
        )?;
        period(&self.connection, id)
    }

    /// Deletes a period that is open.
    pub fn delete_accounting_period(&mut self, id: i64) -> Result<(), StoreError> {
        let current = period(&self.connection, id)?;
        if current.closed {
            return Err(invalid(format!(
                "{} is closed; reopen it before deleting it.",
                current.name
            )));
        }
        self.connection
            .execute("DELETE FROM accounting_periods WHERE id = ?", params![id])?;
        Ok(())
    }

    /// The fiscal year a date falls in, if any.
    pub fn fiscal_year_of(&self, on: &str) -> Result<Option<FiscalYear>, StoreError> {
        let on = validated_date(on.trim())?;
        let id: Option<i64> = self
            .connection
            .query_row(
                "SELECT id FROM fiscal_years WHERE NOT disabled AND CAST(? AS DATE) BETWEEN start_date AND end_date",
                params![on],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match id {
            Some(id) => read_years(&self.connection, Some(id))?.pop(),
            None => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewVoucher, chart::CompanySetup};

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn store() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        let setup: CompanySetup = serde_json::from_value(serde_json::json!({
            "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank",
            "fiscal_year_start": "2026-04-01"
        }))
        .unwrap();
        store.setup_company(setup, day(2026, 6, 1)).unwrap();
        store
    }

    #[test]
    fn setup_records_the_first_fiscal_year() {
        let mut store = store();
        let years = store.fiscal_years().unwrap();
        assert_eq!(years.len(), 1);
        assert_eq!(
            (
                years[0].name.as_str(),
                years[0].start_date.as_str(),
                years[0].end_date.as_str()
            ),
            ("2026-2027", "2026-04-01", "2027-03-31")
        );
        assert!(!years[0].is_short_year);
        assert_eq!(
            store.fiscal_year_of("2026-12-31").unwrap().unwrap().name,
            "2026-2027"
        );
        assert!(store.fiscal_year_of("2027-04-01").unwrap().is_none());
        // ERPNext test_extra_year: the next year follows on.
        let next = store.add_next_fiscal_year().unwrap();
        assert_eq!(
            (
                next.name.as_str(),
                next.start_date.as_str(),
                next.end_date.as_str()
            ),
            ("2027-2028", "2027-04-01", "2028-03-31")
        );
    }

    #[test]
    fn fiscal_years_are_one_year_and_do_not_overlap() {
        let mut store = store();
        let year = |start: &str, end: &str, short: bool| FiscalYearInput {
            name: None,
            start_date: start.into(),
            end_date: end.into(),
            is_short_year: short,
            disabled: false,
        };
        assert!(matches!(
            store.add_fiscal_year(year("2027-04-01", "2028-04-30", false)),
            Err(StoreError::Invalid(_))
        ));
        // ERPNext test_company_fiscal_year_overlap.
        match store.add_fiscal_year(year("2027-01-01", "2027-12-31", false)) {
            Err(StoreError::Conflict(text)) => assert!(text.contains("2026-2027"), "{text}"),
            other => panic!("{other:?}"),
        }
        let short = store
            .add_fiscal_year(year("2027-04-01", "2027-09-30", true))
            .unwrap();
        assert_eq!(short.name, "2027");
        store.delete_fiscal_year(short.id).unwrap();
        assert!(matches!(
            store.delete_fiscal_year(short.id),
            Err(StoreError::Missing(_))
        ));
    }

    // Ported from erpnext test_accounting_period: test_overlap and
    // test_accounting_period (no posting inside a closed period).
    #[test]
    fn closed_periods_refuse_postings_and_periods_do_not_overlap() {
        let mut store = store();
        let year = store.fiscal_years().unwrap()[0].id;
        let months = store.add_monthly_periods(year).unwrap();
        assert_eq!(months.len(), 12);
        assert_eq!(months[0].name, "Apr 2026");
        assert!(
            store.add_monthly_periods(year).unwrap().is_empty(),
            "already there"
        );
        match store.add_accounting_period(AccountingPeriodInput {
            name: "Q1".into(),
            start_date: "2026-04-15".into(),
            end_date: "2026-06-30".into(),
        }) {
            Err(StoreError::Conflict(text)) => assert!(text.contains("Apr 2026"), "{text}"),
            other => panic!("{other:?}"),
        }

        let april = months[0].id;
        // Not ended yet on 2026-04-20.
        assert!(matches!(
            store.close_accounting_period(april, day(2026, 4, 20)),
            Err(StoreError::Invalid(_))
        ));
        assert!(
            store
                .close_accounting_period(april, day(2026, 6, 1))
                .unwrap()
                .closed
        );
        let chart = store.chart_of_accounts().unwrap();
        let ledger = |name: &str| chart.ledgers.iter().find(|l| l.name == name).unwrap().id;
        let (cash, purchase) = (ledger("Cash"), ledger("Purchase"));
        let counter = std::cell::Cell::new(0);
        let payment = |date: &str| -> NewVoucher {
            counter.set(counter.get() + 1);
            serde_json::from_value(serde_json::json!({
                "kind": "payment", "date": date, "amount": "100.00",
                "cash_ledger_id": cash, "other_ledger_id": purchase,
                "request_id": format!("29daeb83-d7be-4576-aca0-{:012}", counter.get())
            }))
            .unwrap()
        };
        match store.add_voucher(payment("2026-04-10")) {
            Err(StoreError::Conflict(text)) => assert!(text.contains("Apr 2026"), "{text}"),
            other => panic!("{other:?}"),
        }
        store.add_voucher(payment("2026-05-10")).unwrap();
        assert!(matches!(
            store.delete_accounting_period(april),
            Err(StoreError::Invalid(_))
        ));
        assert!(!store.reopen_accounting_period(april).unwrap().closed);
        store.add_voucher(payment("2026-04-10")).unwrap();
        store.delete_accounting_period(april).unwrap();
    }
}
