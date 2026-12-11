// Derived from ERPNext (GPL-3.0) erpnext/accounts/doctype/fiscal_year/fiscal_year.py
// and erpnext/accounts/doctype/accounting_period/accounting_period.py @886ab6a,
// modified: pure functions over dates for one company, and monthly periods.

//! Fiscal years and accounting periods (roadmap step 1.9b).

use std::fmt;

use chrono::{Datelike, Months, NaiveDate};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeriodError {
    StartAfterEnd,
    /// ERPNext: "Fiscal Year End Date should be one year after Fiscal Year Start Date".
    NotOneYear {
        expected_end: NaiveDate,
    },
}

impl fmt::Display for PeriodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartAfterEnd => f.write_str("Start Date cannot be after End Date."),
            Self::NotOneYear { expected_end } => write!(
                f,
                "Fiscal Year End Date should be one year after Fiscal Year Start Date ({expected_end}). Mark it as a short year if it is shorter."
            ),
        }
    }
}

impl std::error::Error for PeriodError {}

/// The day before the same date a year later.
pub fn one_year_end(start: NaiveDate) -> NaiveDate {
    start
        .checked_add_months(Months::new(12))
        .and_then(|d| d.pred_opt())
        .unwrap_or(start)
}

/// A fiscal year runs exactly one year, unless it is a short year (allowed in some
/// jurisdictions, e.g. a company's first year).
pub fn validate_fiscal_year(
    start: NaiveDate,
    end: NaiveDate,
    is_short_year: bool,
) -> Result<(), PeriodError> {
    if start > end {
        return Err(PeriodError::StartAfterEnd);
    }
    if !is_short_year && end != one_year_end(start) {
        return Err(PeriodError::NotOneYear {
            expected_end: one_year_end(start),
        });
    }
    Ok(())
}

/// ERPNext's name for a fiscal year: "2026" within one calendar year, else
/// "2026-2027".
pub fn fiscal_year_name(start: NaiveDate, end: NaiveDate) -> String {
    if start.year() == end.year() {
        start.year().to_string()
    } else {
        format!("{}-{}", start.year(), end.year())
    }
}

/// Whether two inclusive date ranges share a day.
pub fn overlaps(a: (NaiveDate, NaiveDate), b: (NaiveDate, NaiveDate)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

/// One period per calendar month from `start` to `end`, the first and last cut to
/// the range, named like "Apr 2026".
pub fn monthly_periods(start: NaiveDate, end: NaiveDate) -> Vec<(String, NaiveDate, NaiveDate)> {
    let mut periods = Vec::new();
    let mut from = start;
    while from <= end {
        let month_start = from.with_day(1).unwrap_or(from);
        let month_end = month_start
            .checked_add_months(Months::new(1))
            .and_then(|d| d.pred_opt())
            .unwrap_or(from);
        let to = month_end.min(end);
        periods.push((from.format("%b %Y").to_string(), from, to));
        match to.succ_opt() {
            Some(next) => from = next,
            None => break,
        }
    }
    periods
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn a_fiscal_year_is_one_year_unless_short() {
        assert!(validate_fiscal_year(date(2026, 4, 1), date(2027, 3, 31), false).is_ok());
        assert!(validate_fiscal_year(date(2028, 3, 1), date(2029, 2, 28), false).is_ok());
        assert_eq!(
            validate_fiscal_year(date(2026, 4, 1), date(2027, 4, 1), false),
            Err(PeriodError::NotOneYear {
                expected_end: date(2027, 3, 31)
            })
        );
        assert!(validate_fiscal_year(date(2026, 10, 1), date(2027, 3, 31), true).is_ok());
        assert_eq!(
            validate_fiscal_year(date(2026, 4, 2), date(2026, 4, 1), true),
            Err(PeriodError::StartAfterEnd)
        );
    }

    // Ported from erpnext test_fiscal_year's naming: one calendar year or two.
    #[test]
    fn fiscal_years_are_named_by_their_calendar_years() {
        assert_eq!(
            fiscal_year_name(date(2026, 4, 1), date(2027, 3, 31)),
            "2026-2027"
        );
        assert_eq!(
            fiscal_year_name(date(2026, 1, 1), date(2026, 12, 31)),
            "2026"
        );
    }

    // Ported from erpnext test_accounting_period.test_overlap.
    #[test]
    fn overlapping_ranges_share_a_day() {
        let april = (date(2026, 4, 1), date(2026, 4, 30));
        assert!(overlaps(april, (date(2026, 4, 30), date(2026, 5, 31))));
        assert!(overlaps(april, (date(2026, 4, 10), date(2026, 4, 12))));
        assert!(!overlaps(april, (date(2026, 5, 1), date(2026, 5, 31))));
    }

    #[test]
    fn monthly_periods_cover_the_range_exactly() {
        let periods = monthly_periods(date(2026, 4, 1), date(2027, 3, 31));
        assert_eq!(periods.len(), 12);
        assert_eq!(
            periods[0],
            ("Apr 2026".into(), date(2026, 4, 1), date(2026, 4, 30))
        );
        assert_eq!(periods[10].2, date(2027, 2, 28));
        assert_eq!(
            periods[11],
            ("Mar 2027".into(), date(2027, 3, 1), date(2027, 3, 31))
        );
        let short = monthly_periods(date(2026, 10, 15), date(2026, 11, 10));
        assert_eq!(
            short,
            [
                ("Oct 2026".into(), date(2026, 10, 15), date(2026, 10, 31)),
                ("Nov 2026".into(), date(2026, 11, 1), date(2026, 11, 10)),
            ]
        );
    }
}
