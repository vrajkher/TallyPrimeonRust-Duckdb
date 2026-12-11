// Derived from ERPNext (GPL-3.0)
// erpnext/accounts/doctype/payment_terms_template/payment_terms_template.py
// @886ab6a, modified: the template's rows are its terms (no separate Payment Term
// master), and a party names the template its invoices use.

//! Payment terms templates in the book (roadmap step 1.9d).

use std::str::FromStr;

use chrono::NaiveDate;
use duckdb::{Connection, OptionalExt, params};
use ot_core::{
    money::{Currency, Decimal, Money},
    payment_terms::{DueBasis, Term, schedule, validate_terms},
};
use serde::{Deserialize, Serialize};

use crate::{
    chart::settings_of,
    store::{Store, StoreError, required_text, validated_date},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PaymentTerms {
    pub id: i64,
    pub name: String,
    pub terms: Vec<Term>,
    /// How many parties use it.
    pub used_by: i64,
    pub revision: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PaymentTermsInput {
    pub name: String,
    pub terms: Vec<Term>,
    #[serde(default)]
    pub revision: Option<i32>,
}

/// `GET /api/v1/payment-terms/{id}/schedule?date=&amount=`.
#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleQuery {
    pub date: String,
    /// A decimal amount in the company currency.
    pub amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScheduledPayment {
    pub due_date: String,
    pub invoice_portion: String,
    pub amount: String,
    pub discount_date: Option<String>,
    pub description: Option<String>,
}

fn invalid(text: impl Into<String>) -> StoreError {
    StoreError::Invalid(text.into())
}

fn name_taken(conn: &Connection, name: &str, except: Option<i64>) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) > 0 FROM payment_terms WHERE name_key = ? AND id <> ?",
        params![name.trim().to_lowercase(), except.unwrap_or(-1)],
        |row| row.get(0),
    )?)
}

fn read_all(conn: &Connection, only: Option<i64>) -> Result<Vec<PaymentTerms>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT t.id, t.name, t.revision,
                (SELECT COUNT(*) FROM parties p WHERE p.payment_terms_id = t.id)
         FROM payment_terms t WHERE (CAST(? AS BIGINT) IS NULL OR t.id = ?) ORDER BY t.name_key",
    )?;
    let mut all = statement
        .query_map(params![only, only], |row| {
            Ok(PaymentTerms {
                id: row.get(0)?,
                name: row.get(1)?,
                revision: row.get(2)?,
                used_by: row.get(3)?,
                terms: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut rows = conn.prepare(
        "SELECT description, CAST(invoice_portion AS VARCHAR), due_basis, credit_days, credit_months,
                CAST(discount_percent AS VARCHAR), discount_days
         FROM payment_terms_rows WHERE terms_id = ? ORDER BY idx",
    )?;
    let decimal = |text: String| Decimal::from_str(&text).unwrap_or_default().normalize();
    for template in &mut all {
        template.terms = rows
            .query_map(params![template.id], |row| {
                Ok(Term {
                    description: row.get(0)?,
                    invoice_portion: decimal(row.get(1)?),
                    due_basis: DueBasis::from_key(&row.get::<_, String>(2)?).unwrap_or_default(),
                    credit_days: row.get::<_, i32>(3)?.max(0) as u32,
                    credit_months: row.get::<_, i32>(4)?.max(0) as u32,
                    discount_percent: row.get::<_, Option<String>>(5)?.map(decimal),
                    discount_days: row.get::<_, Option<i32>>(6)?.map(|d| d.max(0) as u32),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(all)
}

/// The terms of a payment terms template, for invoices.
pub(crate) fn terms_of(conn: &Connection, id: i64) -> Result<Vec<Term>, StoreError> {
    Ok(get(conn, id)?.terms)
}

fn get(conn: &Connection, id: i64) -> Result<PaymentTerms, StoreError> {
    read_all(conn, Some(id))?
        .pop()
        .ok_or_else(|| StoreError::Missing("Payment terms not found.".into()))
}

fn save_rows(conn: &Connection, id: i64, terms: &[Term]) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM payment_terms_rows WHERE terms_id = ?",
        params![id],
    )?;
    for (index, term) in terms.iter().enumerate() {
        conn.execute(
            "INSERT INTO payment_terms_rows (terms_id, idx, description, invoice_portion, due_basis,
                 credit_days, credit_months, discount_percent, discount_days)
             VALUES (?, ?, ?, CAST(? AS DECIMAL(9, 4)), ?, ?, ?, CAST(? AS DECIMAL(9, 4)), ?)",
            params![
                id,
                index as i64 + 1,
                term.description.as_deref().map(str::trim).filter(|d| !d.is_empty()),
                term.invoice_portion.to_string(),
                term.due_basis.key(),
                term.credit_days,
                term.credit_months,
                term.discount_percent.map(|p| p.to_string()),
                term.discount_days,
            ],
        )?;
    }
    Ok(())
}

fn check(terms: &[Term]) -> Result<(), StoreError> {
    for term in terms {
        if term.invoice_portion.normalize().scale() > 4
            || term
                .discount_percent
                .is_some_and(|p| p.normalize().scale() > 4)
        {
            return Err(invalid("Use at most four decimals in percentages."));
        }
    }
    validate_terms(terms).map_err(|e| invalid(e.to_string()))
}

/// Checks that payment terms exist, for parties that name them.
pub(crate) fn check_terms(conn: &Connection, id: Option<i64>) -> Result<Option<i64>, StoreError> {
    if let Some(id) = id {
        get(conn, id).map_err(|_| invalid("Choose existing payment terms."))?;
    }
    Ok(id)
}

/// The "Net N" terms (all due N days after the invoice), added if missing. Tally's
/// credit period of N days becomes these.
pub(crate) fn net_days(conn: &Connection, days: u32) -> Result<i64, StoreError> {
    let name = if days == 0 {
        "Due on receipt".to_owned()
    } else {
        format!("Net {days}")
    };
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM payment_terms WHERE name_key = ?",
            params![name.to_lowercase()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id: i64 = conn.query_row(
        "INSERT INTO payment_terms (name, name_key) VALUES (?, ?) RETURNING id",
        params![name, name.to_lowercase()],
        |row| row.get(0),
    )?;
    save_rows(
        conn,
        id,
        &[Term {
            description: None,
            invoice_portion: Decimal::from(100),
            due_basis: DueBasis::DaysAfterInvoice,
            credit_days: days,
            credit_months: 0,
            discount_percent: None,
            discount_days: None,
        }],
    )?;
    Ok(id)
}

impl Store {
    pub fn payment_terms(&self) -> Result<Vec<PaymentTerms>, StoreError> {
        read_all(&self.connection, None)
    }

    pub fn add_payment_terms(
        &mut self,
        input: PaymentTermsInput,
    ) -> Result<PaymentTerms, StoreError> {
        let name = required_text(&input.name, "the payment terms name", 140)?.to_owned();
        check(&input.terms)?;
        let tx = self.connection.transaction()?;
        if name_taken(&tx, &name, None)? {
            return Err(StoreError::Conflict(format!(
                "Payment terms named {name} already exist."
            )));
        }
        let id: i64 = tx.query_row(
            "INSERT INTO payment_terms (name, name_key) VALUES (?, ?) RETURNING id",
            params![name, name.to_lowercase()],
            |row| row.get(0),
        )?;
        save_rows(&tx, id, &input.terms)?;
        let saved = get(&tx, id)?;
        tx.commit()?;
        Ok(saved)
    }

    pub fn update_payment_terms(
        &mut self,
        id: i64,
        input: PaymentTermsInput,
    ) -> Result<PaymentTerms, StoreError> {
        let name = required_text(&input.name, "the payment terms name", 140)?.to_owned();
        check(&input.terms)?;
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        match input.revision {
            Some(revision) if revision == current.revision => {}
            Some(_) => {
                return Err(StoreError::Conflict(format!(
                    "{} was changed by someone else. Reload it and try again.",
                    current.name
                )));
            }
            None => return Err(invalid("Send the revision you are changing.")),
        }
        if name_taken(&tx, &name, Some(id))? {
            return Err(StoreError::Conflict(format!(
                "Payment terms named {name} already exist."
            )));
        }
        tx.execute(
            "UPDATE payment_terms SET name = ?, name_key = ?, revision = revision + 1 WHERE id = ?",
            params![name, name.to_lowercase(), id],
        )?;
        save_rows(&tx, id, &input.terms)?;
        let saved = get(&tx, id)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Deletes payment terms that no party uses.
    pub fn delete_payment_terms(&mut self, id: i64) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        if current.used_by > 0 {
            let parties = if current.used_by == 1 {
                "1 party".to_owned()
            } else {
                format!("{} parties", current.used_by)
            };
            return Err(invalid(format!(
                "{} is used by {parties}, so it cannot be deleted.",
                current.name
            )));
        }
        tx.execute(
            "DELETE FROM payment_terms_rows WHERE terms_id = ?",
            params![id],
        )?;
        tx.execute("DELETE FROM payment_terms WHERE id = ?", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// When an invoice of `amount` dated `date` would fall due under these terms.
    pub fn payment_schedule(
        &self,
        id: i64,
        query: &ScheduleQuery,
    ) -> Result<Vec<ScheduledPayment>, StoreError> {
        let terms = get(&self.connection, id)?;
        let date = validated_date(query.date.trim())?;
        let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| invalid("Enter a valid date."))?;
        let currency = Currency::new(&settings_of(&self.connection)?.currency)
            .map_err(|e| invalid(e.to_string()))?;
        let amount = currency
            .parse(&query.amount)
            .map_err(|_| invalid(format!("{} is not an amount.", query.amount.trim())))?;
        Ok(schedule(&terms.terms, date, amount.minor())
            .into_iter()
            .map(|part| ScheduledPayment {
                due_date: part.due_date.to_string(),
                invoice_portion: part.invoice_portion.normalize().to_string(),
                amount: Money::from_minor(part.amount_minor, currency.clone())
                    .map(|m| m.to_decimal().to_string())
                    .unwrap_or_default(),
                discount_date: part.discount_date.map(|d| d.to_string()),
                description: part.description,
            })
            .collect())
    }

    /// The payment terms a party's invoices use, if it names any.
    pub fn party_payment_terms(&self, party_id: i64) -> Result<Option<PaymentTerms>, StoreError> {
        let id: Option<i64> = self
            .connection
            .query_row(
                "SELECT payment_terms_id FROM parties WHERE id = ?",
                params![party_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        id.map(|id| get(&self.connection, id)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(portion: i64, days: u32) -> Term {
        Term {
            description: None,
            invoice_portion: Decimal::from(portion),
            due_basis: DueBasis::DaysAfterInvoice,
            credit_days: days,
            credit_months: 0,
            discount_percent: None,
            discount_days: None,
        }
    }

    #[test]
    fn common_terms_are_seeded() {
        let store = Store::open_in_memory().unwrap();
        let names: Vec<String> = store
            .payment_terms()
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["Due on receipt", "Net 15", "Net 30", "Net 60"]);
        let net30 = store
            .payment_terms()
            .unwrap()
            .into_iter()
            .find(|t| t.name == "Net 30")
            .unwrap();
        assert_eq!(net30.terms, [term(100, 30)]);
    }

    #[test]
    fn templates_are_checked_and_schedule_an_invoice() {
        let mut store = Store::open_in_memory().unwrap();
        let bad = PaymentTermsInput {
            name: "Half and half".into(),
            terms: vec![term(50, 0), term(40, 30)],
            revision: None,
        };
        match store.add_payment_terms(bad) {
            Err(StoreError::Invalid(text)) => assert!(text.contains("must equal 100%"), "{text}"),
            other => panic!("{other:?}"),
        }
        let mut early = term(50, 0);
        early.discount_percent = Some(Decimal::from(2));
        early.discount_days = Some(7);
        let split = store
            .add_payment_terms(PaymentTermsInput {
                name: "Half and half".into(),
                terms: vec![early, term(50, 30)],
                revision: None,
            })
            .unwrap();
        let plan = store
            .payment_schedule(
                split.id,
                &ScheduleQuery {
                    date: "2026-04-10".into(),
                    amount: "1000.01".into(),
                },
            )
            .unwrap();
        let rows: Vec<(&str, &str, Option<&str>)> = plan
            .iter()
            .map(|p| {
                (
                    p.due_date.as_str(),
                    p.amount.as_str(),
                    p.discount_date.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("2026-04-10", "500.00", Some("2026-04-17")),
                ("2026-05-10", "500.01", None)
            ]
        );
        assert!(matches!(
            store.add_payment_terms(PaymentTermsInput {
                name: "half AND half".into(),
                terms: vec![term(100, 0)],
                revision: None
            }),
            Err(StoreError::Conflict(_))
        ));
        let mut change = PaymentTermsInput {
            name: "50/50".into(),
            terms: vec![term(50, 0), term(50, 45)],
            revision: None,
        };
        assert!(matches!(
            store.update_payment_terms(split.id, change.clone()),
            Err(StoreError::Invalid(_))
        ));
        change.revision = Some(1);
        let saved = store
            .update_payment_terms(split.id, change.clone())
            .unwrap();
        assert_eq!((saved.name.as_str(), saved.revision), ("50/50", 2));
        assert!(matches!(
            store.update_payment_terms(split.id, change),
            Err(StoreError::Conflict(_))
        ));
    }

    #[test]
    fn a_party_names_its_terms_and_used_terms_stay() {
        let mut store = Store::open_in_memory().unwrap();
        let net30 = store
            .payment_terms()
            .unwrap()
            .into_iter()
            .find(|t| t.name == "Net 30")
            .unwrap();
        let party = store
            .add_party(crate::parties::PartyInput {
                name: "Kiran Mills".into(),
                role: crate::parties::PartyRole::Supplier,
                payment_terms_id: Some(net30.id),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(party.payment_terms_name.as_deref(), Some("Net 30"));
        assert_eq!(
            store.party_payment_terms(party.id).unwrap().unwrap().name,
            "Net 30"
        );
        assert!(matches!(
            store.delete_payment_terms(net30.id),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.add_party(crate::parties::PartyInput {
                name: "Ghost".into(),
                payment_terms_id: Some(999_999),
                ..Default::default()
            }),
            Err(StoreError::Invalid(_))
        ));
        let unused = store
            .payment_terms()
            .unwrap()
            .into_iter()
            .find(|t| t.name == "Net 60")
            .unwrap();
        store.delete_payment_terms(unused.id).unwrap();
    }
}
