// Derived from Frappe Books (AGPL-3.0) frappe_books/accounting/invoice.py
// (calculate_invoice, _calculate_row, _add_row_taxes, _calculate_totals, row_discount,
// _validate_row, _validate_row_discount, InvoicePosting, get_ledger_posting) @953e9b4,
// modified: pure functions over decimals; amounts are rounded half-up to the
// currency's smallest unit, as Frappe's `rounded` does.

//! The invoice engine (roadmap step 2.2): row amounts, item discounts, taxes, totals
//! and the ledger entries an invoice posts.

use std::fmt;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

/// A row's discount: a percentage of its amount, or a fixed amount.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum RowDiscount {
    #[default]
    None,
    Percent(Decimal),
    Amount(Decimal),
}

/// One rate of a row's tax, posted to `account`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxRate {
    pub account: i64,
    /// Percent, e.g. 9 for CGST 9%.
    pub rate: Decimal,
}

/// One invoice row, in the invoice currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// The ledger the row posts to (the item's sales or purchase account).
    pub account: i64,
    pub rate: Decimal,
    /// Negative on a return.
    pub quantity: Decimal,
    #[serde(default)]
    pub discount: RowDiscount,
    #[serde(default)]
    pub taxes: Vec<TaxRate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvoiceError {
    NoRows,
    ZeroQuantity(usize),
    NegativeRate(usize),
    /// "Item discount amount cannot exceed the row amount."
    DiscountTooLarge(usize),
    /// "Item discount percent must be between 0 and 100."
    BadDiscountPercent(usize),
    BadExchangeRate,
    /// "Row #{0}: ... is too large"
    TooLarge(usize),
    /// An item discount needs a discount account to post to.
    DiscountAccount,
}

impl fmt::Display for InvoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRows => f.write_str("At least one invoice item is required."),
            Self::ZeroQuantity(row) => write!(f, "Row #{row}: Item quantity cannot be zero."),
            Self::NegativeRate(row) => write!(f, "Row #{row}: Item rate cannot be negative."),
            Self::DiscountTooLarge(row) => write!(
                f,
                "Row #{row}: Item discount amount cannot exceed the row amount."
            ),
            Self::BadDiscountPercent(row) => write!(
                f,
                "Row #{row}: Item discount percent must be between 0 and 100."
            ),
            Self::BadExchangeRate => f.write_str("Set an exchange rate above zero."),
            Self::TooLarge(row) => write!(f, "Row #{row}: the amount is too large."),
            Self::DiscountAccount => {
                f.write_str("Set a discount account in Accounting Settings to give item discounts.")
            }
        }
    }
}

impl std::error::Error for InvoiceError {}

/// A row's calculated totals, in the invoice currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RowTotals {
    pub amount: Decimal,
    pub discount: Decimal,
    pub tax: Decimal,
    /// The amount less its discount (and, after tax, with its tax).
    pub discounted_total: Decimal,
    pub taxed_total: Decimal,
}

/// The invoice's tax on one account. `rate` is empty when the rows taxed the account
/// at different rates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaxSummary {
    pub account: i64,
    pub rate: Option<Decimal>,
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Calculation {
    pub rows: Vec<RowTotals>,
    pub taxes: Vec<TaxSummary>,
    pub net_total: Decimal,
    pub total_tax: Decimal,
    pub total_discount: Decimal,
    pub grand_total: Decimal,
    /// The grand total in the company currency.
    pub base_grand_total: Decimal,
}

/// Rounds half-up to `precision` decimals, as Frappe's `rounded` does.
pub fn rounded(value: Decimal, precision: u32) -> Decimal {
    value.round_dp_with_strategy(precision, RoundingStrategy::MidpointAwayFromZero)
}

/// The largest amount an invoice may hold, so that minor units fit in 64 bits.
fn too_large(value: Decimal) -> bool {
    value.abs() >= Decimal::from(10_i64.pow(15))
}

fn check_row(index: usize, row: &Row) -> Result<(), InvoiceError> {
    let n = index + 1;
    if row.quantity.is_zero() {
        return Err(InvoiceError::ZeroQuantity(n));
    }
    if row.rate.is_sign_negative() && !row.rate.is_zero() {
        return Err(InvoiceError::NegativeRate(n));
    }
    match row.discount {
        RowDiscount::Percent(p) if p < Decimal::ZERO || p > Decimal::from(100) => {
            Err(InvoiceError::BadDiscountPercent(n))
        }
        _ => Ok(()),
    }
}

fn item_discount(discount: RowDiscount, amount: Decimal, precision: u32) -> Decimal {
    let value = match discount {
        RowDiscount::None => Decimal::ZERO,
        RowDiscount::Amount(a) => a,
        RowDiscount::Percent(p) => amount.abs() * p / Decimal::from(100),
    };
    let value = rounded(value, precision);
    if amount.is_sign_negative() && !amount.is_zero() {
        -value
    } else {
        value
    }
}

/// Calculates an invoice, as Frappe's calculate_invoice: each row's amount is rate
/// times quantity; its discount comes off before tax unless `discount_after_tax`;
/// taxes are summed per account; the grand total is the net total plus taxes less
/// the item discounts.
pub fn calculate(
    rows: &[Row],
    discount_after_tax: bool,
    precision: u32,
    exchange_rate: Decimal,
    company_precision: u32,
) -> Result<Calculation, InvoiceError> {
    if rows.is_empty() {
        return Err(InvoiceError::NoRows);
    }
    if exchange_rate <= Decimal::ZERO {
        return Err(InvoiceError::BadExchangeRate);
    }
    let mut totals = Vec::with_capacity(rows.len());
    let mut taxes: Vec<TaxSummary> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        check_row(index, row)?;
        let amount = rounded(
            row.rate
                .checked_mul(row.quantity)
                .ok_or(InvoiceError::TooLarge(index + 1))?,
            precision,
        );
        if too_large(amount) {
            return Err(InvoiceError::TooLarge(index + 1));
        }
        let discount = item_discount(row.discount, amount, precision);
        if let RowDiscount::Amount(a) = row.discount
            && (a.is_sign_negative() && !a.is_zero() || a > amount.abs())
        {
            return Err(InvoiceError::DiscountTooLarge(index + 1));
        }
        let tax_base = if discount_after_tax {
            amount
        } else {
            amount - discount
        };
        let mut row_tax = Decimal::ZERO;
        for detail in &row.taxes {
            let tax = rounded(tax_base * detail.rate / Decimal::from(100), precision);
            match taxes.iter_mut().find(|t| t.account == detail.account) {
                Some(summary) => {
                    if summary.rate != Some(detail.rate) {
                        // The rows tax the account at different rates.
                        summary.rate = None;
                    }
                    summary.amount += tax;
                }
                None => taxes.push(TaxSummary {
                    account: detail.account,
                    rate: Some(detail.rate),
                    amount: tax,
                }),
            }
            row_tax += tax;
        }
        let (discounted_total, taxed_total, discount) = if discount_after_tax {
            let taxed = amount + row_tax;
            let after = item_discount(row.discount, taxed, precision);
            (taxed - after, taxed, after)
        } else {
            let discounted = amount - discount;
            (discounted, discounted + row_tax, discount)
        };
        totals.push(RowTotals {
            amount,
            discount,
            tax: row_tax,
            discounted_total,
            taxed_total,
        });
    }
    let net_total: Decimal = totals.iter().map(|r| r.amount).sum();
    let total_tax: Decimal = taxes.iter().map(|t| t.amount).sum();
    let total_discount: Decimal = totals.iter().map(|r| r.discount).sum();
    let grand_total = rounded(net_total + total_tax - total_discount, precision);
    let base_grand_total = rounded(grand_total * exchange_rate, company_precision);
    if too_large(base_grand_total) {
        return Err(InvoiceError::TooLarge(rows.len()));
    }
    Ok(Calculation {
        rows: totals,
        taxes,
        net_total,
        total_tax,
        total_discount,
        grand_total,
        base_grand_total,
    })
}

/// Which way an entry goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Debit,
    Credit,
}

/// One ledger entry an invoice posts, in the company currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub account: i64,
    pub side: Side,
    pub amount: Decimal,
    /// Set on the party's own line.
    pub party: Option<i64>,
}

/// The ledger entries of a calculated invoice, as Frappe's InvoicePosting: a sale
/// debits the party and credits the items and taxes; a purchase the other way; a
/// return reverses its invoice. Item discounts post on the party's side to
/// `discount_account`. Amounts are in the company currency at `exchange_rate`.
#[allow(clippy::too_many_arguments)]
pub fn entries(
    calculation: &Calculation,
    rows: &[Row],
    is_purchase: bool,
    is_return: bool,
    party_account: i64,
    party: i64,
    discount_account: Option<i64>,
    exchange_rate: Decimal,
    company_precision: u32,
) -> Result<Vec<Entry>, InvoiceError> {
    let party_credited = is_purchase != is_return;
    let (party_side, item_side) = if party_credited {
        (Side::Credit, Side::Debit)
    } else {
        (Side::Debit, Side::Credit)
    };
    let base = |amount: Decimal| rounded(amount.abs() * exchange_rate, company_precision);
    let mut out = vec![Entry {
        account: party_account,
        side: party_side,
        amount: base(calculation.grand_total),
        party: Some(party),
    }];
    let mut add = |account: i64, side: Side, amount: Decimal| {
        if amount.is_zero() {
            return;
        }
        match out
            .iter_mut()
            .find(|e| e.account == account && e.side == side && e.party.is_none())
        {
            Some(entry) => entry.amount += amount,
            None => out.push(Entry {
                account,
                side,
                amount,
                party: None,
            }),
        }
    };
    for (row, totals) in rows.iter().zip(&calculation.rows) {
        add(row.account, item_side, base(totals.amount));
    }
    for tax in &calculation.taxes {
        add(tax.account, item_side, base(tax.amount));
    }
    if !calculation.total_discount.is_zero() {
        let account = discount_account.ok_or(InvoiceError::DiscountAccount)?;
        add(account, party_side, base(calculation.total_discount));
    }
    // Converting each line separately can leave the base amounts a few smallest units
    // apart; the party's line takes the difference, as it holds the converted total.
    let debit: Decimal = out
        .iter()
        .filter(|e| e.side == Side::Debit)
        .map(|e| e.amount)
        .sum();
    let credit: Decimal = out
        .iter()
        .filter(|e| e.side == Side::Credit)
        .map(|e| e.amount)
        .sum();
    let difference = debit - credit;
    if !difference.is_zero() {
        let party_line = &mut out[0];
        party_line.amount += if party_line.side == Side::Debit {
            -difference
        } else {
            difference
        };
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    const SALES: i64 = 10;
    const TAX: i64 = 20;
    const RECEIVABLE: i64 = 30;
    const DISCOUNT: i64 = 40;

    fn row(rate: &str, quantity: &str, discount: RowDiscount, tax: &str) -> Row {
        Row {
            account: SALES,
            rate: d(rate),
            quantity: d(quantity),
            discount,
            taxes: vec![TaxRate {
                account: TAX,
                rate: d(tax),
            }],
        }
    }

    fn totals(entries: &[Entry]) -> Vec<(i64, Side, Decimal)> {
        let mut out: Vec<_> = entries
            .iter()
            .map(|e| (e.account, e.side, e.amount))
            .collect();
        out.sort_by_key(|e| e.0);
        out
    }

    // Ported from test_party_and_discount_post_opposite_the_items_and_taxes:
    // 2 x 100 less 10% is 180, with 10% tax 198.
    #[test]
    fn party_and_discount_post_opposite_the_items_and_taxes() {
        let rows = [row("100", "2", RowDiscount::Percent(d("10")), "10")];
        let calc = calculate(&rows, false, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(calc.grand_total, d("198"));
        assert_eq!(calc.total_discount, d("20"));
        assert_eq!(calc.taxes[0].amount, d("18"));
        for (purchase, is_return, party_side) in [
            (false, false, Side::Debit),
            (true, false, Side::Credit),
            (false, true, Side::Credit),
            (true, true, Side::Debit),
        ] {
            let item_side = if party_side == Side::Debit {
                Side::Credit
            } else {
                Side::Debit
            };
            let posted = entries(
                &calc,
                &rows,
                purchase,
                is_return,
                RECEIVABLE,
                1,
                Some(DISCOUNT),
                Decimal::ONE,
                2,
            )
            .unwrap();
            assert_eq!(
                totals(&posted),
                [
                    (SALES, item_side, d("200")),
                    (TAX, item_side, d("18")),
                    (RECEIVABLE, party_side, d("198")),
                    (DISCOUNT, party_side, d("20")),
                ],
                "purchase {purchase}, return {is_return}"
            );
        }
    }

    // Ported from test_a_tax_row_has_no_rate_when_its_items_rates_differ.
    #[test]
    fn a_tax_summary_has_no_rate_when_its_rows_rates_differ() {
        let one = [row("100", "1", RowDiscount::None, "10")];
        let calc = calculate(&one, false, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(
            calc.taxes,
            [TaxSummary {
                account: TAX,
                rate: Some(d("10")),
                amount: d("10")
            }]
        );
        let two = [
            row("100", "1", RowDiscount::None, "10"),
            row("100", "1", RowDiscount::None, "5"),
        ];
        let calc = calculate(&two, false, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(
            calc.taxes,
            [TaxSummary {
                account: TAX,
                rate: None,
                amount: d("15")
            }]
        );
    }

    // Ported from test_a_number_too_large_to_store_names_its_row.
    #[test]
    fn rows_are_checked() {
        let huge = [row("1000000", "1000000000000", RowDiscount::None, "0")];
        assert_eq!(
            calculate(&huge, false, 2, Decimal::ONE, 2),
            Err(InvoiceError::TooLarge(1))
        );
        let zero = [row("100", "0", RowDiscount::None, "0")];
        assert_eq!(
            calculate(&zero, false, 2, Decimal::ONE, 2),
            Err(InvoiceError::ZeroQuantity(1))
        );
        let negative = [row("-1", "1", RowDiscount::None, "0")];
        assert_eq!(
            calculate(&negative, false, 2, Decimal::ONE, 2),
            Err(InvoiceError::NegativeRate(1))
        );
        let percent = [row("100", "1", RowDiscount::Percent(d("101")), "0")];
        assert_eq!(
            calculate(&percent, false, 2, Decimal::ONE, 2),
            Err(InvoiceError::BadDiscountPercent(1))
        );
        let amount = [row("100", "1", RowDiscount::Amount(d("100.01")), "0")];
        assert_eq!(
            calculate(&amount, false, 2, Decimal::ONE, 2),
            Err(InvoiceError::DiscountTooLarge(1))
        );
        assert_eq!(
            calculate(&[], false, 2, Decimal::ONE, 2),
            Err(InvoiceError::NoRows)
        );
    }

    #[test]
    fn discount_after_tax_taxes_the_full_amount() {
        // 100 at 18% is 118; 10% off after tax is 11.80.
        let rows = [row("100", "1", RowDiscount::Percent(d("10")), "18")];
        let calc = calculate(&rows, true, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(calc.taxes[0].amount, d("18"));
        assert_eq!(calc.total_discount, d("11.80"));
        assert_eq!(calc.grand_total, d("106.20"));
        let before = calculate(&rows, false, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(before.taxes[0].amount, d("16.20"));
        assert_eq!(before.grand_total, d("106.20"));
    }

    #[test]
    fn rounding_is_half_up_per_tax_line() {
        // 0.125 of tax rounds up to 0.13.
        let rows = [row("1.25", "1", RowDiscount::None, "10")];
        let calc = calculate(&rows, false, 2, Decimal::ONE, 2).unwrap();
        assert_eq!(calc.taxes[0].amount, d("0.13"));
        assert_eq!(calc.grand_total, d("1.38"));
    }

    #[test]
    fn a_foreign_currency_invoice_posts_balanced_base_amounts() {
        // Three rows of USD 33.33 at 83.335 do not convert to a sum that rounds
        // the same way, so the party's line absorbs the difference.
        let rows = vec![row("33.33", "1", RowDiscount::None, "0"); 3];
        let rate = d("83.335");
        let calc = calculate(&rows, false, 2, rate, 2).unwrap();
        assert_eq!(calc.grand_total, d("99.99"));
        assert_eq!(calc.base_grand_total, d("8332.67"));
        let posted = entries(&calc, &rows, false, false, RECEIVABLE, 1, None, rate, 2).unwrap();
        let debit: Decimal = posted
            .iter()
            .filter(|e| e.side == Side::Debit)
            .map(|e| e.amount)
            .sum();
        let credit: Decimal = posted
            .iter()
            .filter(|e| e.side == Side::Credit)
            .map(|e| e.amount)
            .sum();
        assert_eq!(debit, credit);
        assert_eq!(posted[1].amount, d("8332.68"), "three lines of 2777.56");
    }

    #[test]
    fn a_discount_needs_a_discount_account() {
        let rows = [row("100", "1", RowDiscount::Percent(d("10")), "0")];
        let calc = calculate(&rows, false, 2, Decimal::ONE, 2).unwrap();
        assert!(
            entries(
                &calc,
                &rows,
                false,
                false,
                RECEIVABLE,
                1,
                None,
                Decimal::ONE,
                2
            )
            .is_err()
        );
    }
}
