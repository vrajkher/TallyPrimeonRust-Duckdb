// Derived from ERPNext (GPL-3.0)
// erpnext/accounts/doctype/payment_terms_template/payment_terms_template.py and
// erpnext/controllers/accounts_controller.py (get_due_date, get_discount_date)
// @886ab6a, modified: pure functions, and a schedule that splits an amount in minor
// units so the parts always add up to the whole.

//! Payment terms: when an invoice falls due, in one or more instalments
//! (roadmap step 1.9d).

use std::fmt;

use chrono::{Datelike, Days, Months, NaiveDate};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

/// What a term's credit period counts from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DueBasis {
    /// "Day(s) after invoice date".
    #[default]
    DaysAfterInvoice,
    /// "Day(s) after the end of the invoice month".
    DaysAfterMonthEnd,
    /// "Month(s) after the end of the invoice month".
    MonthsAfterMonthEnd,
}

impl DueBasis {
    pub fn key(self) -> &'static str {
        match self {
            Self::DaysAfterInvoice => "days_after_invoice",
            Self::DaysAfterMonthEnd => "days_after_month_end",
            Self::MonthsAfterMonthEnd => "months_after_month_end",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [
            Self::DaysAfterInvoice,
            Self::DaysAfterMonthEnd,
            Self::MonthsAfterMonthEnd,
        ]
        .into_iter()
        .find(|b| b.key() == key)
    }
}

/// One instalment of a payment terms template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    #[serde(default)]
    pub description: Option<String>,
    /// Percent of the invoice due in this instalment, e.g. "50".
    pub invoice_portion: Decimal,
    #[serde(default)]
    pub due_basis: DueBasis,
    #[serde(default)]
    pub credit_days: u32,
    #[serde(default)]
    pub credit_months: u32,
    /// Percent off when paid within `discount_days` of the invoice date.
    #[serde(default)]
    pub discount_percent: Option<Decimal>,
    #[serde(default)]
    pub discount_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermsError {
    NoTerms,
    /// "Combined invoice portion must equal 100%".
    PortionsNot100(Decimal),
    BadPortion(usize),
    /// "The Payment Term at row {0} is possibly a duplicate."
    Duplicate(usize),
    BadDiscount(usize),
    TooLong(usize),
}

impl fmt::Display for TermsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoTerms => f.write_str("Add at least one payment term."),
            Self::PortionsNot100(total) => write!(
                f,
                "Combined invoice portion must equal 100%; the terms add up to {total}%."
            ),
            Self::BadPortion(row) => {
                write!(
                    f,
                    "Row {row}: the invoice portion must be above 0 and at most 100%."
                )
            }
            Self::Duplicate(row) => {
                write!(f, "The Payment Term at row {row} is possibly a duplicate.")
            }
            Self::BadDiscount(row) => write!(
                f,
                "Row {row}: a discount needs a percentage from 0 to 100 and the days it is valid for."
            ),
            Self::TooLong(row) => {
                write!(
                    f,
                    "Row {row}: credit periods are limited to 3650 days or 120 months."
                )
            }
        }
    }
}

impl std::error::Error for TermsError {}

/// ERPNext's PaymentTermsTemplate.validate: portions add up to 100% (to two
/// decimals) and no two rows share a due rule.
pub fn validate_terms(terms: &[Term]) -> Result<(), TermsError> {
    if terms.is_empty() {
        return Err(TermsError::NoTerms);
    }
    let mut total = Decimal::ZERO;
    let mut seen = Vec::new();
    for (index, term) in terms.iter().enumerate() {
        let row = index + 1;
        if term.invoice_portion <= Decimal::ZERO || term.invoice_portion > Decimal::from(100) {
            return Err(TermsError::BadPortion(row));
        }
        if term.credit_days > 3650 || term.credit_months > 120 {
            return Err(TermsError::TooLong(row));
        }
        let discount_ok = match (term.discount_percent, term.discount_days) {
            (None, None) => true,
            (Some(p), Some(_)) => p >= Decimal::ZERO && p <= Decimal::from(100),
            _ => false,
        };
        if !discount_ok {
            return Err(TermsError::BadDiscount(row));
        }
        let rule = (term.due_basis, term.credit_days, term.credit_months);
        if seen.contains(&rule) {
            return Err(TermsError::Duplicate(row));
        }
        seen.push(rule);
        total += term.invoice_portion;
    }
    let total = total.round_dp(2);
    if total != Decimal::from(100) {
        return Err(TermsError::PortionsNot100(total.normalize()));
    }
    Ok(())
}

fn month_end(date: NaiveDate) -> NaiveDate {
    date.with_day(1)
        .and_then(|d| d.checked_add_months(Months::new(1)))
        .and_then(|d| d.pred_opt())
        .unwrap_or(date)
}

/// ERPNext's get_due_date.
pub fn due_date(term: &Term, invoice_date: NaiveDate) -> NaiveDate {
    let days = Days::new(u64::from(term.credit_days));
    match term.due_basis {
        DueBasis::DaysAfterInvoice => invoice_date.checked_add_days(days),
        DueBasis::DaysAfterMonthEnd => month_end(invoice_date).checked_add_days(days),
        DueBasis::MonthsAfterMonthEnd => invoice_date
            .checked_add_months(Months::new(term.credit_months))
            .map(month_end),
    }
    .unwrap_or(invoice_date)
}

/// The last day the early-payment discount applies, if the term has one.
pub fn discount_date(term: &Term, invoice_date: NaiveDate) -> Option<NaiveDate> {
    term.discount_days
        .and_then(|days| invoice_date.checked_add_days(Days::new(u64::from(days))))
}

/// One instalment of an invoice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instalment {
    pub due_date: NaiveDate,
    pub invoice_portion: Decimal,
    /// The amount due, in the currency's smallest unit.
    pub amount_minor: i128,
    pub discount_date: Option<NaiveDate>,
    pub description: Option<String>,
}

/// Splits `amount_minor` across the terms. Each part is rounded half to even and the
/// last takes what is left, so the parts add up to the whole.
pub fn schedule(terms: &[Term], invoice_date: NaiveDate, amount_minor: i128) -> Vec<Instalment> {
    let mut left = amount_minor;
    let count = terms.len();
    terms
        .iter()
        .enumerate()
        .map(|(index, term)| {
            let amount = if index + 1 == count {
                left
            } else {
                let share = Decimal::from_i128_with_scale(amount_minor, 0) * term.invoice_portion
                    / Decimal::from(100);
                let share = share
                    .round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven)
                    .mantissa();
                left -= share;
                share
            };
            Instalment {
                due_date: due_date(term, invoice_date),
                invoice_portion: term.invoice_portion,
                amount_minor: amount,
                discount_date: discount_date(term, invoice_date),
                description: term.description.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn term(portion: i64, basis: DueBasis, days: u32, months: u32) -> Term {
        Term {
            description: None,
            invoice_portion: Decimal::from(portion),
            due_basis: basis,
            credit_days: days,
            credit_months: months,
            discount_percent: None,
            discount_days: None,
        }
    }

    // Ported from erpnext test_create_template and test_duplicate_terms.
    #[test]
    fn portions_add_up_to_100_and_rules_are_unique() {
        let half = term(50, DueBasis::DaysAfterInvoice, 30, 0);
        let rest = term(50, DueBasis::DaysAfterInvoice, 60, 0);
        assert_eq!(validate_terms(&[half.clone(), rest.clone()]), Ok(()));
        assert_eq!(
            validate_terms(std::slice::from_ref(&half)),
            Err(TermsError::PortionsNot100(Decimal::from(50)))
        );
        assert_eq!(
            validate_terms(&[half.clone(), half.clone()]),
            Err(TermsError::Duplicate(2))
        );
        assert_eq!(validate_terms(&[]), Err(TermsError::NoTerms));
        let mut thirds = vec![
            term(0, DueBasis::DaysAfterInvoice, 0, 0),
            term(0, DueBasis::DaysAfterInvoice, 30, 0),
            term(0, DueBasis::DaysAfterInvoice, 60, 0),
        ];
        for t in &mut thirds {
            t.invoice_portion = Decimal::new(3333, 2);
        }
        thirds[2].invoice_portion = Decimal::new(3334, 2);
        assert_eq!(validate_terms(&thirds), Ok(()));
        let mut discount = half.clone();
        discount.discount_percent = Some(Decimal::from(2));
        assert_eq!(
            validate_terms(&[discount, rest]),
            Err(TermsError::BadDiscount(1))
        );
    }

    // Ported from erpnext test_credit_days and get_due_date's three rules.
    #[test]
    fn due_dates_follow_the_rule() {
        let invoice = date(2026, 1, 15);
        assert_eq!(
            due_date(&term(100, DueBasis::DaysAfterInvoice, 30, 0), invoice),
            date(2026, 2, 14)
        );
        assert_eq!(
            due_date(&term(100, DueBasis::DaysAfterMonthEnd, 15, 0), invoice),
            date(2026, 2, 15)
        );
        assert_eq!(
            due_date(&term(100, DueBasis::MonthsAfterMonthEnd, 0, 1), invoice),
            date(2026, 2, 28)
        );
        assert_eq!(
            due_date(
                &term(100, DueBasis::MonthsAfterMonthEnd, 0, 0),
                date(2028, 2, 3)
            ),
            date(2028, 2, 29)
        );
    }

    // Ported from test_no_discount_date_without_discount and
    // test_discount_date_generated_with_discount.
    #[test]
    fn discount_dates_only_with_a_discount() {
        let plain = term(100, DueBasis::DaysAfterInvoice, 30, 0);
        assert_eq!(discount_date(&plain, date(2026, 1, 15)), None);
        let mut early = plain;
        early.discount_percent = Some(Decimal::from(2));
        early.discount_days = Some(10);
        assert_eq!(
            discount_date(&early, date(2026, 1, 15)),
            Some(date(2026, 1, 25))
        );
    }

    #[test]
    fn a_schedule_adds_up_to_the_invoice() {
        let mut terms = vec![
            term(0, DueBasis::DaysAfterInvoice, 0, 0),
            term(0, DueBasis::DaysAfterInvoice, 30, 0),
            term(0, DueBasis::DaysAfterInvoice, 60, 0),
        ];
        for t in &mut terms {
            t.invoice_portion = Decimal::new(3333, 2);
        }
        terms[2].invoice_portion = Decimal::new(3334, 2);
        let parts = schedule(&terms, date(2026, 4, 1), 10_000);
        let amounts: Vec<i128> = parts.iter().map(|p| p.amount_minor).collect();
        assert_eq!(amounts, [3333, 3333, 3334]);
        assert_eq!(amounts.iter().sum::<i128>(), 10_000);
        assert_eq!(parts[1].due_date, date(2026, 5, 1));
        let odd = schedule(&terms, date(2026, 4, 1), 1);
        assert_eq!(odd.iter().map(|p| p.amount_minor).sum::<i128>(), 1);
    }
}
