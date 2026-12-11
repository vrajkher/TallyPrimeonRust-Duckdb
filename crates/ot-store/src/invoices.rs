// Derived from Frappe Books (AGPL-3.0) frappe_books/accounting/invoice.py
// (InvoiceController, PostingInvoiceController, validate_invoice, _populate_row,
// _party_account, _populate_currency) and
// frappe_books/frappe_books/doctype/books_sales_invoice and books_purchase_invoice
// @953e9b4, modified: a submitted invoice posts one voucher, named after it, and
// cancelling it cancels that voucher; rows are priced per item unit.

//! Sales and purchase invoices (roadmap steps 2.3 and 2.4): drafts are saved with
//! their totals, a submit posts the ledger entries, and a cancel reverses them.

use std::str::FromStr;

use chrono::NaiveDate;
use duckdb::{Connection, OptionalExt, Transaction, params};
use ot_core::{
    accounts::{AccountType, RootType},
    doc::{DocStatus, ListStatus, StatusFacts, list_status},
    invoice::{self, Calculation, Row, RowDiscount, RowTotals, Side, TaxRate, TaxSummary},
    money::{Currency, Decimal},
    payment_terms::due_date,
    series::SeriesType,
};
use serde::{Deserialize, Serialize};

use crate::{
    chart::{ChartOfAccounts, chart_of, settings_of},
    exchange_rates::{RateQuery, rate_on},
    series::take_name,
    store::{
        Audit, Posting, PostingSide, Revision, Store, StoreError, ensure_open, read_revision,
        required_text, save_revision, validated_date,
    },
};

/// A sales invoice bills a customer; a purchase invoice records a supplier's bill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceKind {
    Sales,
    Purchase,
}

impl InvoiceKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Sales => "sales",
            Self::Purchase => "purchase",
        }
    }

    fn from_key(key: &str) -> Self {
        if key == "purchase" {
            Self::Purchase
        } else {
            Self::Sales
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sales => "Sales Invoice",
            Self::Purchase => "Purchase Invoice",
        }
    }

    fn series(self) -> SeriesType {
        match self {
            Self::Sales => SeriesType::SalesInvoice,
            Self::Purchase => SeriesType::PurchaseInvoice,
        }
    }

    fn is_purchase(self) -> bool {
        self == Self::Purchase
    }

    fn party_account_type(self) -> AccountType {
        match self {
            Self::Sales => AccountType::Receivable,
            Self::Purchase => AccountType::Payable,
        }
    }
}

/// Tells a present `null` apart from an absent field.
fn some<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// One row as sent. Absent fields take the item's defaults.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceItemInput {
    pub item_id: i64,
    /// A decimal; defaults to 1. Negative only on a return.
    #[serde(default)]
    pub quantity: Option<String>,
    /// A decimal in the invoice currency; defaults to the item's rate.
    #[serde(default)]
    pub rate: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Defaults to the item's sales or purchase account.
    #[serde(default)]
    pub ledger_id: Option<i64>,
    /// Absent follows the item; `null` means no tax.
    #[serde(default, deserialize_with = "some")]
    pub tax_id: Option<Option<i64>>,
    #[serde(default)]
    pub discount_percent: Option<String>,
    #[serde(default)]
    pub discount_amount: Option<String>,
}

/// An invoice as sent to preview, create or update.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceInput {
    pub party_id: i64,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// The number series prefix; defaults to the type's default series. Set once.
    #[serde(default)]
    pub series: Option<String>,
    /// The party's receivable or payable ledger; defaults to the party's.
    #[serde(default)]
    pub ledger_id: Option<i64>,
    /// Defaults to the party's payment terms, else the invoice date.
    #[serde(default)]
    pub due_date: Option<String>,
    /// Company-currency units per unit of the invoice currency; looked up when absent.
    #[serde(default)]
    pub exchange_rate: Option<String>,
    #[serde(default)]
    pub discount_after_tax: bool,
    #[serde(default)]
    pub terms: Option<String>,
    pub items: Vec<InvoiceItemInput>,
    /// The submitted invoice this one returns, making it a credit note (sales) or debit
    /// note (purchases): its quantities count as negative. Set once.
    #[serde(default)]
    pub return_against: Option<i64>,
    /// The revision being changed; required on update.
    #[serde(default)]
    pub revision: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvoiceItem {
    pub item_id: i64,
    pub item_name: String,
    pub description: Option<String>,
    pub quantity: String,
    pub unit: String,
    pub rate: String,
    pub ledger_id: i64,
    pub ledger_name: String,
    pub tax_id: Option<i64>,
    pub tax_name: Option<String>,
    pub discount_percent: Option<String>,
    pub discount_amount: Option<String>,
    pub hsn_code: Option<String>,
    pub amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvoiceTax {
    pub ledger_id: i64,
    pub ledger_name: String,
    /// Empty when the rows taxed the ledger at different rates.
    pub rate: Option<String>,
    pub amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Invoice {
    /// Empty on a preview.
    pub id: Option<i64>,
    pub kind: InvoiceKind,
    /// Empty on a preview: the number is taken when the invoice is first saved.
    pub name: Option<String>,
    pub series: String,
    pub party_id: i64,
    pub party_name: String,
    pub ledger_id: i64,
    pub ledger_name: String,
    pub date: String,
    pub due_date: String,
    pub currency: String,
    pub exchange_rate: String,
    pub discount_after_tax: bool,
    pub terms: Option<String>,
    pub items: Vec<InvoiceItem>,
    pub taxes: Vec<InvoiceTax>,
    pub net_total: String,
    pub total_discount: String,
    pub total_tax: String,
    pub grand_total: String,
    /// The grand total in the company currency.
    pub base_grand_total: String,
    /// What is still to be paid, in the company currency, as Frappe Books keeps it.
    pub outstanding: String,
    pub docstatus: i32,
    /// Saved, Unpaid, Partly Paid, Paid, Return, Return Issued or Cancelled.
    pub status: ListStatus,
    /// The invoice this one returns.
    pub return_against: Option<i64>,
    pub return_against_name: Option<String>,
    /// Submitted returns take back some of this invoice's items, or all of them.
    pub is_returned: bool,
    pub is_fully_returned: bool,
    pub voucher_id: Option<i64>,
    pub revision: i32,
}

/// `GET /api/v1/{sales,purchase}-invoices` filters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InvoiceFilter {
    #[serde(default)]
    pub party_id: Option<i64>,
    /// `draft`, `submitted` or `cancelled`.
    #[serde(default)]
    pub docstatus: Option<String>,
    /// Matches the name or the party.
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    /// The returns against this invoice.
    #[serde(default)]
    pub return_against: Option<i64>,
}

/// `POST .../{id}/return`: what makes the return of an invoice.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnRequest {
    /// `YYYY-MM-DD`.
    pub date: String,
    #[serde(default)]
    pub series: Option<String>,
}

/// `POST .../{id}/submit` and `.../{id}/cancel`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceAction {
    pub revision: i32,
    /// Why it is cancelled; recorded on the voucher.
    #[serde(default)]
    pub reason: Option<String>,
}

fn invalid(text: impl Into<String>) -> StoreError {
    StoreError::Invalid(text.into())
}

fn decimal(text: &str, what: &str, max_scale: u32) -> Result<Decimal, StoreError> {
    Decimal::from_str(text.trim())
        .ok()
        .filter(|d| d.normalize().scale() <= max_scale)
        .ok_or_else(|| invalid(format!("{} is not a valid {what}.", text.trim())))
}

fn show(value: Decimal) -> String {
    value.normalize().to_string()
}

/// A decimal amount as text with the currency's decimals, e.g. "198.00".
fn money(value: Decimal, precision: u32) -> String {
    let mut v = value.round_dp(precision);
    v.rescale(precision);
    v.to_string()
}

fn minor(value: Decimal, precision: u32) -> Result<i64, StoreError> {
    let mut v = value.round_dp(precision);
    v.rescale(precision);
    i64::try_from(v.mantissa()).map_err(|_| invalid("The invoice total is too large."))
}

fn read_decimal(text: Option<String>) -> Option<Decimal> {
    text.and_then(|t| Decimal::from_str(&t).ok())
}

/// Everything a save writes, resolved from the input and the masters.
struct Draft {
    kind: InvoiceKind,
    series: String,
    party_id: i64,
    party_name: String,
    ledger_id: i64,
    date: String,
    due_date: String,
    currency: Currency,
    exchange_rate: Decimal,
    discount_after_tax: bool,
    terms: Option<String>,
    rows: Vec<DraftRow>,
    calculation: Calculation,
    return_against: Option<(i64, String)>,
}

struct DraftRow {
    item_id: i64,
    description: Option<String>,
    quantity: Decimal,
    unit: String,
    rate: Decimal,
    ledger_id: i64,
    tax_id: Option<i64>,
    discount_percent: Option<Decimal>,
    discount_amount: Option<Decimal>,
    hsn_code: Option<String>,
}

struct PartyFacts {
    name: String,
    role: String,
    default_ledger_id: Option<i64>,
    currency: String,
    payment_terms_id: Option<i64>,
}

fn party_facts(conn: &Connection, id: i64) -> Result<PartyFacts, StoreError> {
    conn.query_row(
        "SELECT name, role, default_ledger_id, currency, payment_terms_id FROM parties WHERE id = ?",
        params![id],
        |row| {
            Ok(PartyFacts {
                name: row.get(0)?,
                role: row.get(1)?,
                default_ledger_id: row.get(2)?,
                currency: row.get(3)?,
                payment_terms_id: row.get(4)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| invalid("Choose an existing party."))
}

struct ItemFacts {
    name: String,
    usage: String,
    unit: String,
    is_whole: bool,
    rate_minor: i64,
    description: Option<String>,
    income_ledger_id: i64,
    expense_ledger_id: i64,
    hsn_code: Option<String>,
    tax_id: Option<i64>,
}

fn item_facts(conn: &Connection, id: i64) -> Result<Option<ItemFacts>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT i.name, i.item_usage, i.unit, COALESCE(u.is_whole, FALSE), i.rate_minor,
                    i.description, i.income_ledger_id, i.expense_ledger_id,
                    COALESCE(i.hsn_code, g.hsn_code), COALESCE(i.tax_id, g.tax_id)
             FROM items i
             LEFT JOIN item_groups g ON g.id = i.group_id
             LEFT JOIN units u ON u.name = i.unit
             WHERE i.id = ?",
            params![id],
            |row| {
                Ok(ItemFacts {
                    name: row.get(0)?,
                    usage: row.get(1)?,
                    unit: row.get(2)?,
                    is_whole: row.get(3)?,
                    rate_minor: row.get(4)?,
                    description: row.get(5)?,
                    income_ledger_id: row.get(6)?,
                    expense_ledger_id: row.get(7)?,
                    hsn_code: row.get(8)?,
                    tax_id: row.get(9)?,
                })
            },
        )
        .optional()?)
}

fn tax_rates(conn: &Connection, tax_id: i64) -> Result<Vec<TaxRate>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT ledger_id, CAST(rate AS VARCHAR) FROM tax_details WHERE tax_id = ? ORDER BY idx",
    )?;
    let rows = statement
        .query_map(params![tax_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    if rows.is_empty() {
        return Err(invalid("Choose an existing tax."));
    }
    Ok(rows
        .into_iter()
        .map(|(account, rate)| TaxRate {
            account,
            rate: Decimal::from_str(&rate).unwrap_or_default(),
        })
        .collect())
}

fn check_party_ledger(
    chart: &ChartOfAccounts,
    kind: InvoiceKind,
    id: i64,
) -> Result<(), StoreError> {
    let ledger = chart
        .ledgers
        .iter()
        .find(|l| l.id == id)
        .ok_or_else(|| invalid("Choose an existing ledger."))?;
    let wanted = kind.party_account_type();
    if ledger.effective_type != Some(wanted) {
        return Err(invalid(format!(
            "Account must be of type {}, but {} is not.",
            wanted.label(),
            ledger.name
        )));
    }
    Ok(())
}

/// As Frappe's item_account_root_types: sales go to income, purchases to expenses
/// or, for stock, to assets.
fn check_row_ledger(
    chart: &ChartOfAccounts,
    kind: InvoiceKind,
    row: usize,
    id: i64,
) -> Result<(), StoreError> {
    let ledger = chart
        .ledgers
        .iter()
        .find(|l| l.id == id)
        .ok_or_else(|| invalid(format!("Row #{row}: choose an existing account.")))?;
    let allowed: &[RootType] = match kind {
        InvoiceKind::Sales => &[RootType::Income],
        InvoiceKind::Purchase => &[RootType::Expense, RootType::Asset],
    };
    if !ledger.root_type.is_some_and(|r| allowed.contains(&r)) {
        let wanted = match kind {
            InvoiceKind::Sales => "an Income",
            InvoiceKind::Purchase => "an Expense or Asset",
        };
        return Err(invalid(format!(
            "Row #{row}: Account must be {wanted} account, but {} is not.",
            ledger.name
        )));
    }
    Ok(())
}

fn prepare(
    conn: &Connection,
    kind: InvoiceKind,
    input: &InvoiceInput,
    saved_series: Option<&str>,
    this_id: Option<i64>,
) -> Result<Draft, StoreError> {
    let settings = settings_of(conn)?;
    let original = match input.return_against {
        Some(id) => {
            if !settings.enable_invoice_returns {
                return Err(invalid(
                    "Enable Invoice Returns is turned off in Accounting Settings.",
                ));
            }
            Some(original_facts(conn, kind, id)?)
        }
        None => None,
    };
    let fixed_discounts = original
        .as_ref()
        .map(|o| fixed_discounts_per_unit(conn, o.id))
        .transpose()?
        .unwrap_or_default();
    let company = Currency::new(&settings.currency).map_err(|e| invalid(e.to_string()))?;
    let chart = chart_of(conn)?;
    let date = validated_date(input.date.trim())?.to_owned();
    let day =
        NaiveDate::parse_from_str(&date, "%Y-%m-%d").map_err(|_| invalid("Enter a valid date."))?;

    let party = party_facts(conn, input.party_id)?;
    let role_ok = match kind {
        InvoiceKind::Sales => party.role != "supplier",
        InvoiceKind::Purchase => party.role != "customer",
    };
    if !role_ok {
        return Err(invalid(match kind {
            InvoiceKind::Sales => format!("{} is not a customer.", party.name),
            InvoiceKind::Purchase => format!("{} is not a supplier.", party.name),
        }));
    }

    // As Frappe's _party_account: the party's ledger if it suits, else the company's.
    let ledger_id = match input.ledger_id {
        Some(id) => id,
        None => {
            let suits = |id: &i64| {
                chart
                    .ledgers
                    .iter()
                    .any(|l| l.id == *id && l.effective_type == Some(kind.party_account_type()))
            };
            party
                .default_ledger_id
                .filter(suits)
                .or(match kind {
                    InvoiceKind::Sales => settings.receivable_ledger_id,
                    InvoiceKind::Purchase => settings.payable_ledger_id,
                })
                .ok_or_else(|| {
                    invalid(format!(
                        "Set a default {} account in Accounting Settings.",
                        kind.party_account_type().label()
                    ))
                })?
        }
    };
    check_party_ledger(&chart, kind, ledger_id)?;

    // As Frappe's _populate_currency: bill in the party's currency.
    let currency = Currency::new(&party.currency).map_err(|e| invalid(e.to_string()))?;
    let exchange_rate = if currency.code() == company.code() {
        if let Some(text) = &input.exchange_rate
            && decimal(text, "exchange rate", 9)? != Decimal::ONE
        {
            return Err(invalid(format!(
                "An invoice in {} has an exchange rate of 1.",
                company.code()
            )));
        }
        Decimal::ONE
    } else {
        let rate = match &input.exchange_rate {
            Some(text) => Some(decimal(text, "exchange rate", 9)?),
            None => rate_on(
                conn,
                &RateQuery {
                    from: currency.code().to_owned(),
                    to: company.code().to_owned(),
                    date: date.clone(),
                },
            )?
            .and_then(|found| Decimal::from_str(&found.rate).ok()),
        };
        rate.filter(|r| *r > Decimal::ZERO).ok_or_else(|| {
            invalid(format!(
                "Set an exchange rate from {} to {} above zero.",
                currency.code(),
                company.code()
            ))
        })?
    };

    let due_date = match &input.due_date {
        Some(text) => validated_date(text.trim())?.to_owned(),
        None => match party.payment_terms_id {
            Some(terms_id) => {
                let terms = crate::payment_terms::terms_of(conn, terms_id)?;
                terms
                    .iter()
                    .map(|term| due_date(term, day))
                    .max()
                    .unwrap_or(day)
                    .to_string()
            }
            None => date.clone(),
        },
    };
    if due_date < date {
        return Err(invalid("The due date cannot be before the invoice date."));
    }

    let terms = input
        .terms
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            if t.chars().count() > 5000 {
                Err(invalid("Terms must be 5000 characters or fewer."))
            } else {
                Ok(t.to_owned())
            }
        })
        .transpose()?;

    if input.items.is_empty() {
        return Err(invalid("At least one invoice item is required."));
    }
    if input.items.len() > 500 {
        return Err(invalid("An invoice can have at most 500 rows."));
    }
    let precision = u32::from(currency.precision());
    let mut rows = Vec::with_capacity(input.items.len());
    let mut engine_rows = Vec::with_capacity(input.items.len());
    for (index, row) in input.items.iter().enumerate() {
        let n = index + 1;
        let item = item_facts(conn, row.item_id)?
            .ok_or_else(|| invalid(format!("Row #{n}: choose an existing item.")))?;
        let usage_ok = match kind {
            InvoiceKind::Sales => item.usage != "purchases",
            InvoiceKind::Purchase => item.usage != "sales",
        };
        if !usage_ok {
            return Err(invalid(format!(
                "Row #{n}: {} is not used for {}.",
                item.name,
                match kind {
                    InvoiceKind::Sales => "sales",
                    InvoiceKind::Purchase => "purchases",
                }
            )));
        }
        let quantity = match &row.quantity {
            Some(text) => decimal(text, "quantity", 6)?,
            None => Decimal::ONE,
        };
        // As Frappe's set_quantity_signs: a return takes quantities back, so they are
        // negative; every other invoice's are positive.
        let quantity = if original.is_some() {
            -quantity.abs()
        } else {
            quantity.abs()
        };
        if item.is_whole && !quantity.fract().is_zero() {
            return Err(invalid(format!(
                "Row #{n}: Quantity in {} must be a whole number.",
                item.unit
            )));
        }
        // The item's standard rate is in the company currency.
        let rate = match &row.rate {
            Some(text) => decimal(text, "rate", 6)?,
            None => {
                let base = Decimal::new(item.rate_minor, u32::from(company.precision()));
                invoice::rounded(base / exchange_rate, precision)
            }
        };
        let ledger_id = row.ledger_id.unwrap_or(match kind {
            InvoiceKind::Sales => item.income_ledger_id,
            InvoiceKind::Purchase => item.expense_ledger_id,
        });
        check_row_ledger(&chart, kind, n, ledger_id)?;
        let tax_id = match row.tax_id {
            Some(explicit) => explicit,
            None => item.tax_id,
        };
        let taxes = tax_id.map(|id| tax_rates(conn, id)).transpose()?;
        let discount_percent = row
            .discount_percent
            .as_deref()
            .map(|t| decimal(t, "discount percent", 4))
            .transpose()?
            .filter(|d| !d.is_zero());
        let discount_amount = row
            .discount_amount
            .as_deref()
            .map(|t| decimal(t, "discount amount", 6))
            .transpose()?
            .filter(|d| !d.is_zero());
        // As Frappe's share_fixed_row_discounts: a fixed discount on a return is the
        // original's per unit, times the quantity returned.
        let discount_amount = match (discount_amount, fixed_discounts.get(&row.item_id)) {
            (Some(_), Some(per_unit)) => {
                Some(invoice::rounded(*per_unit * quantity.abs(), precision))
                    .filter(|d| !d.is_zero())
            }
            (amount, _) => amount,
        };
        let discount = match (discount_percent, discount_amount) {
            (Some(_), Some(_)) => {
                return Err(invalid(format!(
                    "Row #{n}: give a discount percent or an amount, not both."
                )));
            }
            (Some(p), None) => RowDiscount::Percent(p),
            (None, Some(a)) => RowDiscount::Amount(a),
            (None, None) => RowDiscount::None,
        };
        let description = row
            .description
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or(item.description.clone());
        if description
            .as_ref()
            .is_some_and(|d| d.chars().count() > 1000)
        {
            return Err(invalid(format!(
                "Row #{n}: the description must be 1000 characters or fewer."
            )));
        }
        engine_rows.push(Row {
            account: ledger_id,
            rate,
            quantity,
            discount,
            taxes: taxes.unwrap_or_default(),
        });
        rows.push(DraftRow {
            item_id: row.item_id,
            description,
            quantity,
            unit: item.unit,
            rate,
            ledger_id,
            tax_id,
            discount_percent,
            discount_amount,
            hsn_code: item.hsn_code,
        });
    }
    let calculation = invoice::calculate(
        &engine_rows,
        input.discount_after_tax,
        precision,
        exchange_rate,
        u32::from(company.precision()),
    )
    .map_err(|e| invalid(e.to_string()))?;
    if !calculation.total_discount.is_zero() && settings.discount_ledger_id.is_none() {
        return Err(invalid(invoice::InvoiceError::DiscountAccount.to_string()));
    }
    if let Some(original) = &original {
        validate_return(
            conn,
            original,
            input.party_id,
            this_id,
            &rows,
            &calculation,
            input.discount_after_tax,
            precision,
        )?;
    }

    let series = match (saved_series, input.series.as_deref()) {
        (Some(saved), Some(asked)) if saved != asked.trim() => {
            return Err(invalid("The number series cannot be changed once saved."));
        }
        (Some(saved), _) => saved.to_owned(),
        (None, Some(asked)) => {
            let asked = asked.trim().to_owned();
            let matches: bool = conn.query_row(
                "SELECT COUNT(*) > 0 FROM number_series WHERE prefix = ? AND reference_type = ?",
                params![asked, kind.series().key()],
                |row| row.get(0),
            )?;
            if !matches {
                return Err(invalid(format!(
                    "{asked} is not a number series for {} documents.",
                    kind.label()
                )));
            }
            asked
        }
        (None, None) => conn
            .query_row(
                "SELECT prefix FROM number_series WHERE reference_type = ? AND is_default",
                params![kind.series().key()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                invalid(format!(
                    "There is no default number series for {} documents.",
                    kind.label()
                ))
            })?,
    };

    Ok(Draft {
        kind,
        series,
        party_id: input.party_id,
        party_name: party.name,
        ledger_id,
        date,
        due_date,
        currency,
        exchange_rate,
        discount_after_tax: input.discount_after_tax,
        terms,
        rows,
        calculation,
        return_against: original.map(|o| (o.id, o.name)),
    })
}

/// The original of a return, as `validate_return` needs it.
struct Original {
    id: i64,
    name: String,
    party_id: i64,
    grand_total: Decimal,
}

fn original_facts(conn: &Connection, kind: InvoiceKind, id: i64) -> Result<Original, StoreError> {
    let found: Option<(String, i64, i32, Option<i64>, String)> = conn
        .query_row(
            "SELECT name, party_id, docstatus, return_against, CAST(grand_total AS VARCHAR)
             FROM invoices WHERE id = ? AND kind = ?",
            params![id, kind.key()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    match found {
        Some((name, party_id, 1, None, total)) => Ok(Original {
            id,
            name,
            party_id,
            grand_total: Decimal::from_str(&total).unwrap_or_default(),
        }),
        _ => Err(invalid(
            "Returns can only reference a submitted original invoice.",
        )),
    }
}

/// Per item: the quantity an invoice's rows hold, as a positive number.
fn item_quantities(
    conn: &Connection,
    sql_where: &str,
    id: i64,
    exclude: Option<i64>,
) -> Result<std::collections::BTreeMap<i64, Decimal>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT r.item_id, CAST(r.quantity AS VARCHAR) FROM invoice_items r
         JOIN invoices i ON i.id = r.invoice_id
         WHERE {sql_where} AND (? IS NULL OR i.id <> ?)"
    ))?;
    let rows = statement
        .query_map(params![id, exclude, exclude], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    let mut out = std::collections::BTreeMap::new();
    for (item, quantity) in rows {
        *out.entry(item).or_insert(Decimal::ZERO) +=
            Decimal::from_str(&quantity).unwrap_or_default().abs();
    }
    Ok(out)
}

const ORIGINAL_ROWS: &str = "i.id = ?";
const SUBMITTED_RETURNS: &str = "i.return_against = ? AND i.docstatus = 1";

/// As Frappe's _fixed_discounts_per_unit: per item, the original's fixed discounts
/// over the quantity they were given on.
fn fixed_discounts_per_unit(
    conn: &Connection,
    original_id: i64,
) -> Result<std::collections::BTreeMap<i64, Decimal>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT item_id, CAST(SUM(discount_amount) AS VARCHAR), CAST(SUM(ABS(quantity)) AS VARCHAR)
         FROM invoice_items WHERE invoice_id = ? AND discount_amount IS NOT NULL
         GROUP BY item_id",
    )?;
    let rows = statement
        .query_map(params![original_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(item, discount, quantity)| {
            let quantity = Decimal::from_str(&quantity).ok().filter(|q| !q.is_zero())?;
            Some((item, Decimal::from_str(&discount).ok()? / quantity))
        })
        .collect())
}

/// What each row of a saved invoice charges per unit, net of its discount and with its
/// tax, worked out again from its rows; and how many taxes each row has.
fn unit_values(conn: &Connection, invoice_id: i64) -> Result<Vec<(i64, Decimal)>, StoreError> {
    let (discount_after_tax, rate, currency): (bool, String, String) = conn.query_row(
        "SELECT discount_after_tax, CAST(exchange_rate AS VARCHAR), currency FROM invoices WHERE id = ?",
        params![invoice_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let precision = u32::from(
        Currency::new(&currency)
            .unwrap_or_else(|_| Currency::inr())
            .precision(),
    );
    let mut statement = conn.prepare(
        "SELECT item_id, ledger_id, CAST(rate AS VARCHAR), CAST(quantity AS VARCHAR), tax_id,
                CAST(discount_percent AS VARCHAR), CAST(discount_amount AS VARCHAR)
         FROM invoice_items WHERE invoice_id = ? ORDER BY idx",
    )?;
    type Line = (
        i64,
        i64,
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    );
    let lines = statement
        .query_map(params![invoice_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect::<duckdb::Result<Vec<Line>>>()?;
    let mut items = Vec::with_capacity(lines.len());
    let mut rows = Vec::with_capacity(lines.len());
    for (item, account, rate, quantity, tax_id, percent, amount) in lines {
        let d = |t: &str| Decimal::from_str(t).unwrap_or_default();
        items.push(item);
        rows.push(Row {
            account,
            rate: d(&rate),
            quantity: d(&quantity),
            discount: match (read_decimal(percent), read_decimal(amount)) {
                (Some(p), _) => RowDiscount::Percent(p),
                (None, Some(a)) => RowDiscount::Amount(a),
                _ => RowDiscount::None,
            },
            taxes: tax_id
                .map(|id| tax_rates(conn, id))
                .transpose()?
                .unwrap_or_default(),
        });
    }
    let calc = invoice::calculate(
        &rows,
        discount_after_tax,
        precision,
        Decimal::from_str(&rate).unwrap_or(Decimal::ONE),
        precision,
    )
    .map_err(|e| invalid(e.to_string()))?;
    Ok(items
        .into_iter()
        .zip(rows.iter().zip(&calc.rows))
        .map(|(item, (row, totals))| (item, unit_value(row, totals, discount_after_tax)))
        .collect())
}

/// As Frappe's _unit_value.
fn unit_value(row: &Row, totals: &RowTotals, discount_after_tax: bool) -> Decimal {
    let total = if discount_after_tax {
        totals.discounted_total
    } else {
        totals.taxed_total
    };
    if row.quantity.is_zero() {
        Decimal::ZERO
    } else {
        (total / row.quantity).abs()
    }
}

/// As Frappe's validate_return: a return takes back no more of each item than its
/// invoice held, at no more than it was sold for, and no more value than it billed.
#[allow(clippy::too_many_arguments)]
fn validate_return(
    conn: &Connection,
    original: &Original,
    party_id: i64,
    this_id: Option<i64>,
    rows: &[DraftRow],
    calculation: &Calculation,
    discount_after_tax: bool,
    precision: u32,
) -> Result<(), StoreError> {
    if original.party_id != party_id {
        return Err(invalid(
            "A return must use the same party as the original invoice.",
        ));
    }
    let item_name = |id: i64| -> Result<String, StoreError> {
        Ok(
            conn.query_row("SELECT name FROM items WHERE id = ?", params![id], |r| {
                r.get(0)
            })?,
        )
    };
    // As _validate_returned_rows.
    let sold = item_quantities(conn, ORIGINAL_ROWS, original.id, None)?;
    let mut returned = item_quantities(conn, SUBMITTED_RETURNS, original.id, this_id)?;
    let earlier_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoice_items r JOIN invoices i ON i.id = r.invoice_id
         WHERE i.return_against = ? AND i.docstatus = 1 AND (? IS NULL OR i.id <> ?)",
        params![original.id, this_id, this_id],
        |row| row.get(0),
    )?;
    for row in rows {
        *returned.entry(row.item_id).or_insert(Decimal::ZERO) += row.quantity.abs();
    }
    for (item, quantity) in &returned {
        let moved = sold.get(item).copied().unwrap_or_default();
        if *quantity > moved {
            return Err(invalid(format!(
                "Returns of {} exceed the quantity of {} in {}.",
                item_name(*item)?,
                show(moved),
                original.name
            )));
        }
    }
    // As _validate_returned_rates: at most what each item was sold for per unit.
    let mut best: std::collections::BTreeMap<i64, Decimal> = std::collections::BTreeMap::new();
    for (item, value) in unit_values(conn, original.id)? {
        let entry = best.entry(item).or_insert(Decimal::ZERO);
        *entry = (*entry).max(value);
    }
    let unit = Decimal::new(1, precision);
    let mut tax_counts = Vec::with_capacity(rows.len());
    for row in rows {
        let count = match row.tax_id {
            Some(id) => tax_rates(conn, id)?.len(),
            None => 0,
        };
        tax_counts.push(count);
    }
    for (index, ((row, totals), taxes)) in rows
        .iter()
        .zip(&calculation.rows)
        .zip(&tax_counts)
        .enumerate()
    {
        let Some(sold_at) = best.get(&row.item_id) else {
            continue;
        };
        let value = if row.quantity.is_zero() {
            Decimal::ZERO
        } else {
            let total = if discount_after_tax {
                totals.discounted_total
            } else {
                totals.taxed_total
            };
            (total / row.quantity).abs()
        };
        if value > *sold_at + unit * Decimal::from(2 + *taxes as i64) {
            return Err(invalid(format!(
                "Row #{}: {} cannot be returned at more than it was sold for in {}.",
                index + 1,
                item_name(row.item_id)?,
                original.name
            )));
        }
    }
    // As _validate_value.
    let earlier: String = conn.query_row(
        "SELECT CAST(COALESCE(SUM(ABS(grand_total)), 0) AS VARCHAR) FROM invoices
         WHERE return_against = ? AND docstatus = 1 AND (? IS NULL OR id <> ?)",
        params![original.id, this_id, this_id],
        |row| row.get(0),
    )?;
    let total = Decimal::from_str(&earlier).unwrap_or_default() + calculation.grand_total.abs();
    let billed = original.grand_total.abs();
    let tolerance = unit * Decimal::from(earlier_rows + rows.len() as i64);
    if total > billed + tolerance {
        return Err(invalid(format!(
            "Returns against {} cannot exceed its value of {}.",
            original.name,
            money(billed, precision)
        )));
    }
    Ok(())
}

/// As Frappe's update_return_status: what the submitted returns of an invoice take back.
fn update_return_status(tx: &Transaction<'_>, original_id: i64) -> Result<(), StoreError> {
    let sold = item_quantities(tx, ORIGINAL_ROWS, original_id, None)?;
    let returned = item_quantities(tx, SUBMITTED_RETURNS, original_id, None)?;
    let is_returned = returned.values().any(|q| !q.is_zero());
    let is_fully_returned = !sold.is_empty()
        && sold
            .iter()
            .all(|(item, q)| returned.get(item).is_some_and(|r| r >= q));
    tx.execute(
        "UPDATE invoices SET is_returned = ?, is_fully_returned = ? WHERE id = ?",
        params![is_returned, is_fully_returned, original_id],
    )?;
    Ok(())
}

/// The input that would save a stored invoice again, to check it again.
fn input_of(invoice: &Invoice) -> InvoiceInput {
    InvoiceInput {
        party_id: invoice.party_id,
        date: invoice.date.clone(),
        series: Some(invoice.series.clone()),
        ledger_id: Some(invoice.ledger_id),
        due_date: Some(invoice.due_date.clone()),
        exchange_rate: Some(invoice.exchange_rate.clone()),
        discount_after_tax: invoice.discount_after_tax,
        terms: invoice.terms.clone(),
        items: invoice
            .items
            .iter()
            .map(|row| InvoiceItemInput {
                item_id: row.item_id,
                quantity: Some(row.quantity.clone()),
                rate: Some(row.rate.clone()),
                description: row.description.clone(),
                ledger_id: Some(row.ledger_id),
                tax_id: Some(row.tax_id),
                discount_percent: row.discount_percent.clone(),
                discount_amount: row.discount_amount.clone(),
            })
            .collect(),
        return_against: invoice.return_against,
        revision: None,
    }
}

fn ledger_name(chart: &ChartOfAccounts, id: i64) -> String {
    chart
        .ledgers
        .iter()
        .find(|l| l.id == id)
        .map(|l| l.name.clone())
        .unwrap_or_default()
}

/// The invoice a draft would save, for previews.
fn present(conn: &Connection, draft: &Draft) -> Result<Invoice, StoreError> {
    let chart = chart_of(conn)?;
    let precision = u32::from(draft.currency.precision());
    let company_precision = u32::from(
        Currency::new(&settings_of(conn)?.currency)
            .map_err(|e| invalid(e.to_string()))?
            .precision(),
    );
    let calc = &draft.calculation;
    let mut items = Vec::with_capacity(draft.rows.len());
    for (row, totals) in draft.rows.iter().zip(&calc.rows) {
        let item_name: String = conn.query_row(
            "SELECT name FROM items WHERE id = ?",
            params![row.item_id],
            |r| r.get(0),
        )?;
        let tax_name: Option<String> = row
            .tax_id
            .map(|id| {
                conn.query_row("SELECT name FROM taxes WHERE id = ?", params![id], |r| {
                    r.get(0)
                })
            })
            .transpose()?;
        items.push(InvoiceItem {
            item_id: row.item_id,
            item_name,
            description: row.description.clone(),
            quantity: show(row.quantity),
            unit: row.unit.clone(),
            rate: money(row.rate, precision),
            ledger_id: row.ledger_id,
            ledger_name: ledger_name(&chart, row.ledger_id),
            tax_id: row.tax_id,
            tax_name,
            discount_percent: row.discount_percent.map(show),
            discount_amount: row.discount_amount.map(|d| money(d, precision)),
            hsn_code: row.hsn_code.clone(),
            amount: money(totals.amount, precision),
        });
    }
    Ok(Invoice {
        id: None,
        kind: draft.kind,
        name: None,
        series: draft.series.clone(),
        party_id: draft.party_id,
        party_name: draft.party_name.clone(),
        ledger_id: draft.ledger_id,
        ledger_name: ledger_name(&chart, draft.ledger_id),
        date: draft.date.clone(),
        due_date: draft.due_date.clone(),
        currency: draft.currency.code().to_owned(),
        exchange_rate: show(draft.exchange_rate),
        discount_after_tax: draft.discount_after_tax,
        terms: draft.terms.clone(),
        items,
        taxes: calc
            .taxes
            .iter()
            .map(|t| InvoiceTax {
                ledger_id: t.account,
                ledger_name: ledger_name(&chart, t.account),
                rate: t.rate.map(show),
                amount: money(t.amount, precision),
            })
            .collect(),
        net_total: money(calc.net_total, precision),
        total_discount: money(calc.total_discount, precision),
        total_tax: money(calc.total_tax, precision),
        grand_total: money(calc.grand_total, precision),
        base_grand_total: money(calc.base_grand_total, company_precision),
        outstanding: money(Decimal::ZERO, company_precision),
        docstatus: 0,
        status: ListStatus::Saved,
        return_against: draft.return_against.as_ref().map(|(id, _)| *id),
        return_against_name: draft.return_against.as_ref().map(|(_, name)| name.clone()),
        is_returned: false,
        is_fully_returned: false,
        voucher_id: None,
        revision: 0,
    })
}

fn write_rows(tx: &Transaction<'_>, id: i64, draft: &Draft) -> Result<(), StoreError> {
    tx.execute(
        "DELETE FROM invoice_items WHERE invoice_id = ?",
        params![id],
    )?;
    tx.execute(
        "DELETE FROM invoice_taxes WHERE invoice_id = ?",
        params![id],
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO invoice_items (invoice_id, idx, item_id, description, quantity, unit, rate,
            ledger_id, tax_id, discount_percent, discount_amount, hsn_code, amount)
         VALUES (?, ?, ?, ?, CAST(? AS DECIMAL(24, 6)), ?, CAST(? AS DECIMAL(24, 6)), ?, ?,
                 CAST(? AS DECIMAL(9, 4)), CAST(? AS DECIMAL(24, 6)), ?, CAST(? AS DECIMAL(24, 6)))",
    )?;
    for (idx, (row, totals)) in (1i32..).zip(draft.rows.iter().zip(&draft.calculation.rows)) {
        insert.execute(params![
            id,
            idx,
            row.item_id,
            row.description,
            row.quantity.to_string(),
            row.unit,
            row.rate.to_string(),
            row.ledger_id,
            row.tax_id,
            row.discount_percent.map(|d| d.to_string()),
            row.discount_amount.map(|d| d.to_string()),
            row.hsn_code,
            totals.amount.to_string(),
        ])?;
    }
    let mut insert = tx.prepare(
        "INSERT INTO invoice_taxes (invoice_id, idx, ledger_id, rate, amount)
         VALUES (?, ?, ?, CAST(? AS DECIMAL(9, 4)), CAST(? AS DECIMAL(24, 6)))",
    )?;
    for (idx, tax) in (1i32..).zip(&draft.calculation.taxes) {
        insert.execute(params![
            id,
            idx,
            tax.account,
            tax.rate.map(|r| r.to_string()),
            tax.amount.to_string(),
        ])?;
    }
    Ok(())
}

const HEADER: &str = "
    SELECT i.id, i.kind, i.name, i.series, i.party_id, p.name, i.ledger_id, l.name,
           CAST(i.invoice_date AS VARCHAR), CAST(i.due_date AS VARCHAR), i.currency,
           CAST(i.exchange_rate AS VARCHAR), i.discount_after_tax, i.terms,
           CAST(i.net_total AS VARCHAR), CAST(i.total_discount AS VARCHAR),
           CAST(i.total_tax AS VARCHAR), CAST(i.grand_total AS VARCHAR),
           CAST(i.base_grand_total AS VARCHAR), CAST(i.outstanding AS VARCHAR),
           i.docstatus, i.voucher_id, i.revision, i.return_against, o.name,
           COALESCE(i.is_returned, FALSE), COALESCE(i.is_fully_returned, FALSE)
    FROM invoices i
    LEFT JOIN parties p ON p.id = i.party_id
    LEFT JOIN ledgers l ON l.id = i.ledger_id
    LEFT JOIN invoices o ON o.id = i.return_against";

fn read_header(row: &duckdb::Row<'_>) -> duckdb::Result<Invoice> {
    let currency = Currency::new(&row.get::<_, String>(10)?).unwrap_or_else(|_| Currency::inr());
    let precision = u32::from(currency.precision());
    let amount = |text: Option<String>| money(read_decimal(text).unwrap_or_default(), precision);
    let docstatus: i32 = row.get(20)?;
    Ok(Invoice {
        id: Some(row.get(0)?),
        kind: InvoiceKind::from_key(&row.get::<_, String>(1)?),
        name: Some(row.get(2)?),
        series: row.get(3)?,
        party_id: row.get(4)?,
        party_name: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        ledger_id: row.get(6)?,
        ledger_name: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        date: row.get(8)?,
        due_date: row.get(9)?,
        currency: currency.code().to_owned(),
        exchange_rate: read_decimal(row.get(11)?).map(show).unwrap_or_default(),
        discount_after_tax: row.get(12)?,
        terms: row.get(13)?,
        items: vec![],
        taxes: vec![],
        net_total: amount(row.get(14)?),
        total_discount: amount(row.get(15)?),
        total_tax: amount(row.get(16)?),
        grand_total: amount(row.get(17)?),
        // Fixed up with the company precision by `finish`.
        base_grand_total: row.get::<_, Option<String>>(18)?.unwrap_or_default(),
        // Fixed up with the company precision by `finish`.
        outstanding: row.get::<_, Option<String>>(19)?.unwrap_or_default(),
        docstatus,
        status: ListStatus::Saved,
        return_against: row.get(23)?,
        return_against_name: row.get(24)?,
        is_returned: row.get(25)?,
        is_fully_returned: row.get(26)?,
        voucher_id: row.get(21)?,
        revision: row.get(22)?,
    })
}

/// Sets the list status and the company-currency amount.
fn finish(invoice: &mut Invoice, company_precision: u32) {
    let base = Decimal::from_str(&invoice.base_grand_total).unwrap_or_default();
    invoice.base_grand_total = money(base, company_precision);
    let status = DocStatus::from_i32(invoice.docstatus).unwrap_or(DocStatus::Draft);
    let outstanding = Decimal::from_str(&invoice.outstanding).unwrap_or_default();
    invoice.outstanding = money(outstanding, company_precision);
    invoice.status = list_status(
        status,
        invoice.return_against.is_some(),
        &StatusFacts::Invoice {
            outstanding,
            base_grand_total: base,
            is_returned: invoice.is_returned,
            is_fully_returned: invoice.is_fully_returned,
        },
    );
}

fn get(conn: &Connection, kind: InvoiceKind, id: i64) -> Result<Invoice, StoreError> {
    let mut invoice = conn
        .query_row(
            &format!("{HEADER} WHERE i.id = ? AND i.kind = ?"),
            params![id, kind.key()],
            read_header,
        )
        .optional()?
        .ok_or_else(|| StoreError::Missing(format!("{} not found.", kind.label())))?;
    let precision = u32::from(
        Currency::new(&invoice.currency)
            .unwrap_or_else(|_| Currency::inr())
            .precision(),
    );
    let mut statement = conn.prepare(
        "SELECT r.item_id, it.name, r.description, CAST(r.quantity AS VARCHAR), r.unit,
                CAST(r.rate AS VARCHAR), r.ledger_id, l.name, r.tax_id, t.name,
                CAST(r.discount_percent AS VARCHAR), CAST(r.discount_amount AS VARCHAR),
                r.hsn_code, CAST(r.amount AS VARCHAR)
         FROM invoice_items r
         LEFT JOIN items it ON it.id = r.item_id
         LEFT JOIN ledgers l ON l.id = r.ledger_id
         LEFT JOIN taxes t ON t.id = r.tax_id
         WHERE r.invoice_id = ? ORDER BY r.idx",
    )?;
    invoice.items = statement
        .query_map(params![id], |row| {
            Ok(InvoiceItem {
                item_id: row.get(0)?,
                item_name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                description: row.get(2)?,
                quantity: read_decimal(row.get(3)?).map(show).unwrap_or_default(),
                unit: row.get(4)?,
                rate: money(read_decimal(row.get(5)?).unwrap_or_default(), precision),
                ledger_id: row.get(6)?,
                ledger_name: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                tax_id: row.get(8)?,
                tax_name: row.get(9)?,
                discount_percent: read_decimal(row.get(10)?).map(show),
                discount_amount: read_decimal(row.get(11)?).map(|d| money(d, precision)),
                hsn_code: row.get(12)?,
                amount: money(read_decimal(row.get(13)?).unwrap_or_default(), precision),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    let mut statement = conn.prepare(
        "SELECT t.ledger_id, l.name, CAST(t.rate AS VARCHAR), CAST(t.amount AS VARCHAR)
         FROM invoice_taxes t LEFT JOIN ledgers l ON l.id = t.ledger_id
         WHERE t.invoice_id = ? ORDER BY t.idx",
    )?;
    invoice.taxes = statement
        .query_map(params![id], |row| {
            Ok(InvoiceTax {
                ledger_id: row.get(0)?,
                ledger_name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                rate: read_decimal(row.get(2)?).map(show),
                amount: money(read_decimal(row.get(3)?).unwrap_or_default(), precision),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    let company = company_precision(conn)?;
    finish(&mut invoice, company);
    Ok(invoice)
}

fn company_precision(conn: &Connection) -> Result<u32, StoreError> {
    Ok(u32::from(
        Currency::new(&settings_of(conn)?.currency)
            .map_err(|e| invalid(e.to_string()))?
            .precision(),
    ))
}

fn check_revision(current: &Invoice, revision: Option<i32>) -> Result<(), StoreError> {
    match revision {
        Some(r) if r == current.revision => Ok(()),
        Some(_) => Err(StoreError::Conflict(format!(
            "{} was changed by someone else. Reload it and try again.",
            current.name.as_deref().unwrap_or("The invoice")
        ))),
        None => Err(invalid("Send the revision you are changing.")),
    }
}

fn save_totals(tx: &Transaction<'_>, id: i64, draft: &Draft) -> Result<(), StoreError> {
    let calc = &draft.calculation;
    tx.execute(
        "UPDATE invoices SET party_id = ?, ledger_id = ?, invoice_date = CAST(? AS DATE),
            due_date = CAST(? AS DATE), currency = ?, exchange_rate = CAST(? AS DECIMAL(24, 9)),
            discount_after_tax = ?, terms = ?, net_total = CAST(? AS DECIMAL(24, 6)),
            total_discount = CAST(? AS DECIMAL(24, 6)), total_tax = CAST(? AS DECIMAL(24, 6)),
            grand_total = CAST(? AS DECIMAL(24, 6)), base_grand_total = CAST(? AS DECIMAL(24, 6)),
            outstanding = 0, return_against = ?
         WHERE id = ?",
        params![
            draft.party_id,
            draft.ledger_id,
            draft.date,
            draft.due_date,
            draft.currency.code(),
            draft.exchange_rate.to_string(),
            draft.discount_after_tax,
            draft.terms,
            calc.net_total.to_string(),
            calc.total_discount.to_string(),
            calc.total_tax.to_string(),
            calc.grand_total.to_string(),
            calc.base_grand_total.to_string(),
            draft.return_against.as_ref().map(|(id, _)| *id),
            id
        ],
    )?;
    write_rows(tx, id, draft)
}

/// The engine rows and totals of a saved invoice, from what it stored.
fn saved_calculation(conn: &Connection, id: i64) -> Result<(Vec<Row>, Calculation), StoreError> {
    let mut statement = conn.prepare(
        "SELECT ledger_id, CAST(amount AS VARCHAR) FROM invoice_items
         WHERE invoice_id = ? ORDER BY idx",
    )?;
    let lines = statement
        .query_map(params![id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    let mut rows = Vec::with_capacity(lines.len());
    let mut totals = Vec::with_capacity(lines.len());
    for (account, amount) in lines {
        let amount = Decimal::from_str(&amount).unwrap_or_default();
        rows.push(Row {
            account,
            rate: amount,
            quantity: Decimal::ONE,
            discount: RowDiscount::None,
            taxes: vec![],
        });
        totals.push(RowTotals {
            amount,
            discount: Decimal::ZERO,
            tax: Decimal::ZERO,
            discounted_total: amount,
            taxed_total: amount,
        });
    }
    let mut statement = conn.prepare(
        "SELECT ledger_id, CAST(rate AS VARCHAR), CAST(amount AS VARCHAR) FROM invoice_taxes
         WHERE invoice_id = ? ORDER BY idx",
    )?;
    let taxes = statement
        .query_map(params![id], |row| {
            Ok(TaxSummary {
                account: row.get(0)?,
                rate: read_decimal(row.get(1)?),
                amount: read_decimal(row.get(2)?).unwrap_or_default(),
            })
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    let (net, discount, tax, grand, base): (String, String, String, String, String) = conn
        .query_row(
            "SELECT CAST(net_total AS VARCHAR), CAST(total_discount AS VARCHAR),
                    CAST(total_tax AS VARCHAR), CAST(grand_total AS VARCHAR),
                    CAST(base_grand_total AS VARCHAR)
             FROM invoices WHERE id = ?",
            params![id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    let d = |t: &str| Decimal::from_str(t).unwrap_or_default();
    Ok((
        rows,
        Calculation {
            rows: totals,
            taxes,
            net_total: d(&net),
            total_tax: d(&tax),
            total_discount: d(&discount),
            grand_total: d(&grand),
            base_grand_total: d(&base),
        },
    ))
}

impl Store {
    /// What saving `input` would store, without saving or taking a number.
    pub fn preview_invoice(
        &self,
        kind: InvoiceKind,
        input: &InvoiceInput,
    ) -> Result<Invoice, StoreError> {
        let draft = prepare(&self.connection, kind, input, None, None)?;
        let mut invoice = present(&self.connection, &draft)?;
        let company = company_precision(&self.connection)?;
        invoice.base_grand_total = money(draft.calculation.base_grand_total, company);
        Ok(invoice)
    }

    pub fn invoices(
        &self,
        kind: InvoiceKind,
        filter: &InvoiceFilter,
    ) -> Result<Vec<Invoice>, StoreError> {
        let docstatus = match filter.docstatus.as_deref().map(str::trim) {
            None | Some("") => None,
            Some("draft") => Some(0),
            Some("submitted") => Some(1),
            Some("cancelled") => Some(2),
            Some(other) => {
                return Err(invalid(format!(
                    "{other} is not a status. Use draft, submitted or cancelled."
                )));
            }
        };
        let from = filter.from.as_deref().map(validated_date).transpose()?;
        let to = filter.to.as_deref().map(validated_date).transpose()?;
        let q = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", q.to_lowercase()));
        let mut statement = self.connection.prepare(&format!(
            "{HEADER}
             WHERE i.kind = ?
               AND (? IS NULL OR i.party_id = ?)
               AND (? IS NULL OR i.docstatus = ?)
               AND (? IS NULL OR i.invoice_date >= CAST(? AS DATE))
               AND (? IS NULL OR i.invoice_date <= CAST(? AS DATE))
               AND (? IS NULL OR lower(i.name) LIKE ? OR lower(p.name) LIKE ?)
               AND (? IS NULL OR i.return_against = ?)
             ORDER BY i.invoice_date DESC, i.id DESC
             LIMIT 500"
        ))?;
        let mut invoices = statement
            .query_map(
                params![
                    kind.key(),
                    filter.party_id,
                    filter.party_id,
                    docstatus,
                    docstatus,
                    from,
                    from,
                    to,
                    to,
                    q,
                    q,
                    q,
                    filter.return_against,
                    filter.return_against
                ],
                read_header,
            )?
            .collect::<duckdb::Result<Vec<_>>>()?;
        let company = company_precision(&self.connection)?;
        for invoice in &mut invoices {
            finish(invoice, company);
        }
        Ok(invoices)
    }

    pub fn invoice(&self, kind: InvoiceKind, id: i64) -> Result<Invoice, StoreError> {
        get(&self.connection, kind, id)
    }

    /// Saves a new draft, taking its number from the series.
    pub fn add_invoice(
        &mut self,
        kind: InvoiceKind,
        input: InvoiceInput,
    ) -> Result<Invoice, StoreError> {
        let tx = self.connection.transaction()?;
        let draft = prepare(&tx, kind, &input, None, None)?;
        let name = take_name(&tx, kind.series(), Some(&draft.series))?;
        let id: i64 = tx.query_row(
            "INSERT INTO invoices (kind, name, series, party_id, ledger_id, invoice_date, due_date,
                currency, exchange_rate, net_total, total_discount, total_tax, grand_total,
                base_grand_total, outstanding)
             VALUES (?, ?, ?, ?, ?, CAST(? AS DATE), CAST(? AS DATE), ?, 1, 0, 0, 0, 0, 0, 0)
             RETURNING id",
            params![
                kind.key(),
                name,
                draft.series,
                draft.party_id,
                draft.ledger_id,
                draft.date,
                draft.due_date,
                draft.currency.code()
            ],
            |row| row.get(0),
        )?;
        save_totals(&tx, id, &draft)?;
        let invoice = get(&tx, kind, id)?;
        tx.commit()?;
        Ok(invoice)
    }

    /// Replaces a draft. Submitted and cancelled invoices cannot be edited.
    pub fn update_invoice(
        &mut self,
        kind: InvoiceKind,
        id: i64,
        input: InvoiceInput,
    ) -> Result<Invoice, StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, kind, id)?;
        check_revision(&current, input.revision)?;
        if current.docstatus != 0 {
            return Err(StoreError::Conflict(format!(
                "{} is {} and cannot be edited.",
                current.name.as_deref().unwrap_or_default(),
                if current.docstatus == 1 {
                    "submitted"
                } else {
                    "cancelled"
                }
            )));
        }
        if input.return_against != current.return_against {
            return Err(invalid(
                "The invoice a return is against cannot be changed once saved.",
            ));
        }
        let draft = prepare(&tx, kind, &input, Some(&current.series), Some(id))?;
        save_totals(&tx, id, &draft)?;
        tx.execute(
            "UPDATE invoices SET revision = revision + 1 WHERE id = ?",
            params![id],
        )?;
        let invoice = get(&tx, kind, id)?;
        tx.commit()?;
        Ok(invoice)
    }

    /// Saves a draft return of what earlier returns have not taken back, as Frappe's
    /// map_return: a credit note for a sales invoice, a debit note for a purchase.
    pub fn draft_return(
        &mut self,
        kind: InvoiceKind,
        id: i64,
        request: &ReturnRequest,
    ) -> Result<Invoice, StoreError> {
        let (original, remaining) = {
            let conn = &self.connection;
            if !settings_of(conn)?.enable_invoice_returns {
                return Err(invalid(
                    "Enable Invoice Returns is turned off in Accounting Settings.",
                ));
            }
            let original = get(conn, kind, id)?;
            if original.return_against.is_some() {
                return Err(invalid("Create a return from the original invoice."));
            }
            if original.is_fully_returned {
                return Err(invalid("This invoice is already fully returned."));
            }
            let sold = item_quantities(conn, ORIGINAL_ROWS, id, None)?;
            let returned = item_quantities(conn, SUBMITTED_RETURNS, id, None)?;
            let remaining: std::collections::BTreeMap<i64, Decimal> = sold
                .into_iter()
                .map(|(item, q)| (item, q - returned.get(&item).copied().unwrap_or_default()))
                .collect();
            (original, remaining)
        };
        let mut remaining = remaining;
        let mut input = input_of(&original);
        input.date = request.date.clone();
        input.series = request.series.clone();
        input.due_date = None;
        input.return_against = Some(id);
        input.items.retain_mut(|row| {
            let left = remaining.entry(row.item_id).or_insert(Decimal::ZERO);
            let wanted = row
                .quantity
                .as_deref()
                .and_then(|q| Decimal::from_str(q).ok())
                .unwrap_or(Decimal::ONE)
                .abs();
            let quantity = wanted.min(*left);
            *left -= quantity;
            row.quantity = Some(show(-quantity));
            quantity > Decimal::ZERO
        });
        if input.items.is_empty() {
            return Err(invalid("This invoice is already fully returned."));
        }
        // The return keeps its invoice's exchange rate, as Frappe maps it.
        self.add_invoice(kind, input)
    }

    /// Deletes a draft. A submitted invoice is cancelled instead.
    pub fn delete_invoice(&mut self, kind: InvoiceKind, id: i64) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, kind, id)?;
        if current.docstatus != 0 {
            return Err(StoreError::Conflict(format!(
                "Only draft invoices can be deleted. Cancel {} instead.",
                current.name.as_deref().unwrap_or_default()
            )));
        }
        tx.execute(
            "DELETE FROM invoice_items WHERE invoice_id = ?",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM invoice_taxes WHERE invoice_id = ?",
            params![id],
        )?;
        tx.execute("DELETE FROM invoices WHERE id = ?", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// Submits a draft: posts its ledger entries as one voucher named after it.
    pub fn submit_invoice(
        &mut self,
        kind: InvoiceKind,
        id: i64,
        action: &InvoiceAction,
        actor: &str,
    ) -> Result<Invoice, StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, kind, id)?;
        check_revision(&current, Some(action.revision))?;
        if current.docstatus != 0 {
            return Err(StoreError::Conflict(format!(
                "{} has already been {}.",
                current.name.as_deref().unwrap_or_default(),
                if current.docstatus == 1 {
                    "submitted"
                } else {
                    "cancelled"
                }
            )));
        }
        ensure_open(&tx, &current.date)?;
        if current.return_against.is_some() {
            // Other returns may have been submitted since this one was saved.
            prepare(
                &tx,
                kind,
                &input_of(&current),
                Some(&current.series),
                Some(id),
            )?;
        }
        let settings = settings_of(&tx)?;
        let company = company_precision(&tx)?;
        let (rows, calculation) = saved_calculation(&tx, id)?;
        let exchange_rate = Decimal::from_str(&current.exchange_rate).unwrap_or(Decimal::ONE);
        let entries = invoice::entries(
            &calculation,
            &rows,
            kind.is_purchase(),
            current.return_against.is_some(),
            current.ledger_id,
            current.party_id,
            settings.discount_ledger_id,
            exchange_rate,
            company,
        )
        .map_err(|e| invalid(e.to_string()))?;
        let name = current.name.clone().unwrap_or_default();
        let postings = entries
            .iter()
            .map(|entry| {
                Ok(Posting {
                    ledger_id: entry.account,
                    side: match entry.side {
                        Side::Debit => PostingSide::Debit,
                        Side::Credit => PostingSide::Credit,
                    },
                    amount: minor(entry.amount, company)?,
                    narration: String::new(),
                    allocations: vec![],
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let voucher_id: i64 = tx.query_row(
            "INSERT INTO book_vouchers (kind, local_number)
             SELECT 'other', COALESCE(MAX(local_number), 0) + 1 FROM book_vouchers WHERE kind = 'other'
             RETURNING id",
            [],
            |row| row.get(0),
        )?;
        let revision = Revision {
            code: name.clone(),
            type_name: match (kind, current.return_against.is_some()) {
                (InvoiceKind::Sales, true) => "Credit Note".to_owned(),
                (InvoiceKind::Purchase, true) => "Debit Note".to_owned(),
                _ => kind.label().to_owned(),
            },
            series: current.series.clone(),
            date: current.date.clone(),
            status: "posted".into(),
            cash_ledger_id: None,
            reference: current.party_name.clone(),
            narration: current.terms.clone().unwrap_or_default(),
            source_revision: None,
            postings,
        };
        save_revision(
            &tx,
            voucher_id,
            1,
            None,
            &revision,
            Audit {
                actor,
                action: "posted",
                reason: "",
            },
        )?;
        tx.execute(
            "UPDATE invoices SET docstatus = 1, voucher_id = ?, outstanding = base_grand_total,
                revision = revision + 1
             WHERE id = ?",
            params![voucher_id, id],
        )?;
        if let Some(original_id) = current.return_against {
            update_return_status(&tx, original_id)?;
        }
        let invoice = get(&tx, kind, id)?;
        tx.commit()?;
        Ok(invoice)
    }

    /// Cancels a submitted invoice and its voucher.
    pub fn cancel_invoice(
        &mut self,
        kind: InvoiceKind,
        id: i64,
        action: &InvoiceAction,
        actor: &str,
    ) -> Result<Invoice, StoreError> {
        let reason = required_text(action.reason.as_deref().unwrap_or_default(), "Reason", 500)?;
        let tx = self.connection.transaction()?;
        let current = get(&tx, kind, id)?;
        check_revision(&current, Some(action.revision))?;
        let name = current.name.clone().unwrap_or_default();
        if current.docstatus != 1 {
            return Err(StoreError::Conflict(format!(
                "Only submitted invoices can be cancelled, and {name} is not."
            )));
        }
        if current.outstanding != current.base_grand_total {
            return Err(StoreError::Conflict(format!(
                "{name} has payments. Cancel them first."
            )));
        }
        let returns: i64 = tx.query_row(
            "SELECT COUNT(*) FROM invoices WHERE return_against = ? AND docstatus = 1",
            params![id],
            |row| row.get(0),
        )?;
        if returns > 0 {
            return Err(StoreError::Conflict(format!(
                "{name} has returns. Cancel them first."
            )));
        }
        ensure_open(&tx, &current.date)?;
        let voucher_id = current
            .voucher_id
            .ok_or_else(|| StoreError::Conflict(format!("{name} has no ledger entries.")))?;
        let version: i32 = tx.query_row(
            "SELECT MAX(revision) FROM voucher_revisions WHERE voucher_id = ?",
            params![voucher_id],
            |row| row.get(0),
        )?;
        crate::store::ensure_unmatched(&tx, voucher_id, version)?;
        let mut revision = read_revision(&tx, voucher_id, version)?;
        revision.status = "cancelled".into();
        save_revision(
            &tx,
            voucher_id,
            version + 1,
            None,
            &revision,
            Audit {
                actor,
                action: "cancelled",
                reason,
            },
        )?;
        tx.execute(
            "UPDATE invoices SET docstatus = 2, outstanding = 0, revision = revision + 1
             WHERE id = ?",
            params![id],
        )?;
        if let Some(original_id) = current.return_against {
            update_return_status(&tx, original_id)?;
        }
        let invoice = get(&tx, kind, id)?;
        tx.commit()?;
        Ok(invoice)
    }
}

/// The invoice that posted a voucher, if any: such a voucher changes only through it.
pub(crate) fn invoice_of_voucher(
    conn: &Connection,
    voucher_id: i64,
) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT name FROM invoices WHERE voucher_id = ?",
            params![voucher_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chart::CompanySetup,
        items::ItemInput,
        parties::{PartyInput, PartyRole},
        reports::Period,
    };

    fn text(err: &StoreError) -> String {
        match err {
            StoreError::Invalid(m) | StoreError::Conflict(m) | StoreError::Missing(m) => m.clone(),
            other => format!("{other:?}"),
        }
    }

    fn store() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        let setup: CompanySetup = serde_json::from_value(serde_json::json!({
            "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
        }))
        .unwrap();
        store
            .setup_company(setup, NaiveDate::from_ymd_opt(2026, 4, 1).unwrap())
            .unwrap();
        store
    }

    fn party(store: &mut Store, name: &str, role: PartyRole, currency: &str) -> i64 {
        store
            .add_party(PartyInput {
                name: name.into(),
                role,
                currency: Some(currency.into()),
                ..Default::default()
            })
            .unwrap()
            .id
    }

    fn item(store: &mut Store, name: &str, rate: &str) -> i64 {
        store
            .add_item(ItemInput {
                name: name.into(),
                rate: Some(rate.into()),
                ..Default::default()
            })
            .unwrap()
            .id
    }

    fn tax(store: &Store, name: &str) -> i64 {
        crate::taxes::find_tax(store, name).unwrap().unwrap().id
    }

    fn row(item_id: i64, quantity: &str) -> InvoiceItemInput {
        InvoiceItemInput {
            item_id,
            quantity: Some(quantity.into()),
            ..Default::default()
        }
    }

    fn input(party_id: i64, items: Vec<InvoiceItemInput>) -> InvoiceInput {
        InvoiceInput {
            party_id,
            date: "2026-05-10".into(),
            items,
            ..Default::default()
        }
    }

    fn balances(store: &Store) -> Vec<(String, String, String)> {
        let report = store
            .trial_balance(Period {
                from: "2026-04-01".into(),
                to: "2027-03-31".into(),
            })
            .unwrap();
        let value = serde_json::to_value(report).unwrap();
        value["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["debit_paise"] != "0" || r["credit_paise"] != "0")
            .map(|r| {
                (
                    r["ledger"].as_str().unwrap_or_default().to_owned(),
                    r["debit_paise"].as_str().unwrap_or_default().to_owned(),
                    r["credit_paise"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn a_sales_invoice_posts_on_submit_and_reverses_on_cancel() {
        let mut store = store();
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let gst = tax(&store, "GST-18");
        let mut line = row(rice, "2");
        line.tax_id = Some(Some(gst));
        let draft = store
            .add_invoice(InvoiceKind::Sales, input(customer, vec![line]))
            .unwrap();
        assert_eq!(draft.name.as_deref(), Some("SINV-1001"));
        assert_eq!(draft.status, ListStatus::Saved);
        assert_eq!(draft.net_total, "200.00");
        assert_eq!(draft.total_tax, "36.00");
        assert_eq!(draft.grand_total, "236.00");
        assert_eq!(draft.taxes.len(), 2, "CGST and SGST");
        assert_eq!(draft.taxes[0].rate.as_deref(), Some("9"));
        assert_eq!(draft.ledger_name, "Debtors");
        assert!(balances(&store).is_empty(), "a draft posts nothing");

        let submitted = store
            .submit_invoice(
                InvoiceKind::Sales,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        assert_eq!(submitted.status, ListStatus::Unpaid);
        assert_eq!(submitted.outstanding, "236.00");
        let posted = balances(&store);
        assert!(
            posted.contains(&("Debtors".into(), "23600".into(), "0".into())),
            "{posted:?}"
        );
        assert!(
            posted.contains(&("Sales".into(), "0".into(), "20000".into())),
            "{posted:?}"
        );

        // The voucher changes only through its invoice.
        let voucher = submitted.voucher_id.unwrap();
        assert_eq!(
            invoice_of_voucher(&store.connection, voucher)
                .unwrap()
                .as_deref(),
            Some("SINV-1001")
        );

        let err = store
            .update_invoice(
                InvoiceKind::Sales,
                draft.id.unwrap(),
                InvoiceInput {
                    revision: Some(submitted.revision),
                    ..input(customer, vec![row(rice, "1")])
                },
            )
            .unwrap_err();
        assert!(text(&err).contains("cannot be edited"), "{err:?}");

        let cancelled = store
            .cancel_invoice(
                InvoiceKind::Sales,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: submitted.revision,
                    reason: Some("Billed twice".into()),
                },
                "tester",
            )
            .unwrap();
        assert_eq!(cancelled.status, ListStatus::Cancelled);
        assert!(balances(&store).is_empty(), "{:?}", balances(&store));
    }

    #[test]
    fn a_purchase_invoice_credits_the_supplier() {
        let mut store = store();
        let supplier = party(&mut store, "Mehta Mills", PartyRole::Supplier, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let draft = store
            .add_invoice(InvoiceKind::Purchase, input(supplier, vec![row(rice, "3")]))
            .unwrap();
        assert_eq!(draft.name.as_deref(), Some("PINV-1001"));
        assert_eq!(draft.ledger_name, "Creditors");
        store
            .submit_invoice(
                InvoiceKind::Purchase,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        let posted = balances(&store);
        assert!(
            posted.contains(&("Creditors".into(), "0".into(), "30000".into())),
            "{posted:?}"
        );
        assert!(
            posted.contains(&("Purchase".into(), "30000".into(), "0".into())),
            "{posted:?}"
        );
    }

    #[test]
    fn parties_and_items_must_suit_the_invoice() {
        let mut store = store();
        let supplier = party(&mut store, "Mehta Mills", PartyRole::Supplier, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let err = store
            .preview_invoice(InvoiceKind::Sales, &input(supplier, vec![row(rice, "1")]))
            .unwrap_err();
        assert_eq!(text(&err), "Mehta Mills is not a customer.");
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let err = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![]))
            .unwrap_err();
        assert_eq!(text(&err), "At least one invoice item is required.");
        let err = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![row(rice, "1.5")]))
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Row #1: Quantity in Unit must be a whole number."
        );
        let mut line = row(rice, "1");
        line.discount_percent = Some("10".into());
        line.discount_amount = Some("5".into());
        let err = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![line]))
            .unwrap_err();
        assert!(text(&err).contains("not both"), "{err:?}");
    }

    #[test]
    fn a_foreign_currency_invoice_needs_a_rate_and_posts_in_rupees() {
        let mut store = store();
        let customer = party(&mut store, "Acme Inc", PartyRole::Customer, "USD");
        let widget = item(&mut store, "Widget", "0");
        let mut line = row(widget, "3");
        line.rate = Some("33.33".into());
        let err = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![line.clone()]))
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Set an exchange rate from USD to INR above zero."
        );
        store
            .set_exchange_rate(
                serde_json::from_value(serde_json::json!({
                    "from_currency": "USD", "to_currency": "INR",
                    "rate": "83.335", "date": "2026-05-01"
                }))
                .unwrap(),
            )
            .unwrap();
        let preview = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![line.clone()]))
            .unwrap();
        assert_eq!(preview.exchange_rate, "83.335");
        assert_eq!(preview.grand_total, "99.99");
        assert_eq!(preview.base_grand_total, "8332.67");
        assert_eq!(preview.name, None);

        let draft = store
            .add_invoice(InvoiceKind::Sales, input(customer, vec![line]))
            .unwrap();
        store
            .submit_invoice(
                InvoiceKind::Sales,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        let posted = balances(&store);
        assert!(
            posted.contains(&("Debtors".into(), "833267".into(), "0".into())),
            "{posted:?}"
        );
        assert!(
            posted.contains(&("Sales".into(), "0".into(), "833267".into())),
            "{posted:?}"
        );
    }

    #[test]
    fn a_draft_keeps_its_number_and_checks_its_revision() {
        let mut store = store();
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let draft = store
            .add_invoice(InvoiceKind::Sales, input(customer, vec![row(rice, "1")]))
            .unwrap();
        let id = draft.id.unwrap();
        let err = store
            .update_invoice(
                InvoiceKind::Sales,
                id,
                input(customer, vec![row(rice, "2")]),
            )
            .unwrap_err();
        assert_eq!(text(&err), "Send the revision you are changing.");
        let updated = store
            .update_invoice(
                InvoiceKind::Sales,
                id,
                InvoiceInput {
                    revision: Some(draft.revision),
                    ..input(customer, vec![row(rice, "2")])
                },
            )
            .unwrap();
        assert_eq!(updated.name, draft.name);
        assert_eq!(updated.grand_total, "200.00");
        let stale = store.update_invoice(
            InvoiceKind::Sales,
            id,
            InvoiceInput {
                revision: Some(draft.revision),
                ..input(customer, vec![row(rice, "3")])
            },
        );
        assert!(matches!(stale, Err(StoreError::Conflict(_))));
        // A failed save does not use up a number.
        let bad = store.add_invoice(InvoiceKind::Sales, input(customer, vec![]));
        assert!(bad.is_err());
        let next = store
            .add_invoice(InvoiceKind::Sales, input(customer, vec![row(rice, "1")]))
            .unwrap();
        assert_eq!(next.name.as_deref(), Some("SINV-1002"));
        store.delete_invoice(InvoiceKind::Sales, id).unwrap();
        assert_eq!(
            store
                .invoices(InvoiceKind::Sales, &InvoiceFilter::default())
                .unwrap()
                .len(),
            1
        );
    }

    fn enable_returns(store: &mut Store) {
        store
            .update_accounting_settings(crate::chart::SettingsUpdate {
                enable_invoice_returns: Some(true),
                ..Default::default()
            })
            .unwrap();
    }

    fn submitted(store: &mut Store, kind: InvoiceKind, input: InvoiceInput) -> Invoice {
        let draft = store.add_invoice(kind, input).unwrap();
        store
            .submit_invoice(
                kind,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap()
    }

    fn return_of(original: i64, party_id: i64, items: Vec<InvoiceItemInput>) -> InvoiceInput {
        InvoiceInput {
            date: "2026-05-15".into(),
            return_against: Some(original),
            ..input(party_id, items)
        }
    }

    // Ported from test_return_quantities_are_negative and
    // test_other_invoices_have_positive_quantities.
    #[test]
    fn returns_have_negative_quantities_and_invoices_positive() {
        let mut store = store();
        enable_returns(&mut store);
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let invoice = store
            .preview_invoice(InvoiceKind::Sales, &input(customer, vec![row(rice, "-2")]))
            .unwrap();
        assert_eq!(invoice.items[0].quantity, "2");
        let original = submitted(
            &mut store,
            InvoiceKind::Sales,
            input(customer, vec![row(rice, "2")]),
        );
        let credit = store
            .preview_invoice(
                InvoiceKind::Sales,
                &return_of(original.id.unwrap(), customer, vec![row(rice, "1")]),
            )
            .unwrap();
        assert_eq!(credit.items[0].quantity, "-1");
        assert_eq!(credit.grand_total, "-100.00");
        assert_eq!(credit.return_against_name.as_deref(), Some("SINV-1001"));
    }

    #[test]
    fn a_credit_note_reverses_its_invoice_and_is_refunded() {
        let mut store = store();
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let original = submitted(
            &mut store,
            InvoiceKind::Sales,
            input(customer, vec![row(rice, "2")]),
        );
        let original_id = original.id.unwrap();
        let request = ReturnRequest {
            date: "2026-05-15".into(),
            series: None,
        };
        let err = store
            .draft_return(InvoiceKind::Sales, original_id, &request)
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Enable Invoice Returns is turned off in Accounting Settings."
        );
        enable_returns(&mut store);
        let draft = store
            .draft_return(InvoiceKind::Sales, original_id, &request)
            .unwrap();
        assert_eq!(draft.name.as_deref(), Some("SINV-1002"));
        assert_eq!(draft.items[0].quantity, "-2");
        assert_eq!(draft.grand_total, "-200.00");
        let credit = store
            .submit_invoice(
                InvoiceKind::Sales,
                draft.id.unwrap(),
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        assert_eq!(credit.status, ListStatus::Return);
        assert_eq!(credit.outstanding, "-200.00");
        let original = store.invoice(InvoiceKind::Sales, original_id).unwrap();
        assert_eq!(original.status, ListStatus::ReturnIssued);
        assert!(original.is_fully_returned);
        let rows = balances(&store);
        for ledger in ["Sales", "Debtors"] {
            assert!(
                rows.contains(&(ledger.into(), "20000".into(), "20000".into())),
                "{ledger}: {rows:?}"
            );
        }
        let err = store
            .draft_return(InvoiceKind::Sales, original_id, &request)
            .unwrap_err();
        assert_eq!(text(&err), "This invoice is already fully returned.");
        let err = store
            .cancel_invoice(
                InvoiceKind::Sales,
                original_id,
                &InvoiceAction {
                    revision: original.revision,
                    reason: Some("x".into()),
                },
                "tester",
            )
            .unwrap_err();
        assert_eq!(text(&err), "SINV-1001 has returns. Cancel them first.");

        // The customer is refunded with a payment the other way.
        let cash = store
            .payment_methods()
            .unwrap()
            .into_iter()
            .find(|m| m.name == "Cash")
            .unwrap()
            .id;
        let refund = store
            .add_payment(crate::payments::PaymentInput {
                date: "2026-05-16".into(),
                payment_method_id: cash,
                allocations: vec![crate::payments::AllocationInput {
                    invoice_id: credit.id.unwrap(),
                    amount: None,
                }],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(refund.payment_type, crate::payments::PaymentType::Pay);
        assert_eq!(refund.amount, "200.00");
        store
            .submit_payment(
                refund.id.unwrap(),
                &crate::payments::PaymentAction {
                    revision: refund.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        let credit = store
            .invoice(InvoiceKind::Sales, credit.id.unwrap())
            .unwrap();
        assert_eq!(credit.outstanding, "0.00");
        assert!(balances(&store).contains(&("Cash".into(), "0".into(), "20000".into())));

        // Cancelling the credit note reopens the original's return.
        let err = store
            .cancel_invoice(
                InvoiceKind::Sales,
                credit.id.unwrap(),
                &InvoiceAction {
                    revision: credit.revision,
                    reason: Some("x".into()),
                },
                "tester",
            )
            .unwrap_err();
        assert_eq!(text(&err), "SINV-1002 has payments. Cancel them first.");
    }

    // Ported from test_partial_returns_share_fixed_discounts.
    #[test]
    fn partial_returns_share_fixed_discounts() {
        for (row_discount, refund) in [("20", "-90.00"), ("150", "-25.00")] {
            let mut store = store();
            enable_returns(&mut store);
            let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
            let rice = item(&mut store, "Basmati Rice", "100");
            let original = submitted(
                &mut store,
                InvoiceKind::Sales,
                input(
                    customer,
                    vec![InvoiceItemInput {
                        discount_amount: Some(row_discount.into()),
                        ..row(rice, "2")
                    }],
                ),
            );
            for _ in 0..2 {
                let credit = submitted(
                    &mut store,
                    InvoiceKind::Sales,
                    return_of(
                        original.id.unwrap(),
                        customer,
                        vec![InvoiceItemInput {
                            discount_amount: Some(row_discount.into()),
                            ..row(rice, "1")
                        }],
                    ),
                );
                assert_eq!(credit.grand_total, refund, "discount {row_discount}");
            }
            let original = store
                .invoice(InvoiceKind::Sales, original.id.unwrap())
                .unwrap();
            assert_eq!(original.status, ListStatus::ReturnIssued);
        }
    }

    // Ported from test_return_cannot_credit_more_than_was_billed and validate_return.
    #[test]
    fn a_return_takes_back_no_more_than_was_billed() {
        let mut store = store();
        enable_returns(&mut store);
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer, "INR");
        let other = party(&mut store, "Mehta Mills", PartyRole::Customer, "INR");
        let rice = item(&mut store, "Basmati Rice", "100");
        let original = submitted(
            &mut store,
            InvoiceKind::Sales,
            input(
                customer,
                ["100", "50"]
                    .into_iter()
                    .map(|rate| InvoiceItemInput {
                        rate: Some(rate.into()),
                        ..row(rice, "1")
                    })
                    .collect(),
            ),
        );
        let id = original.id.unwrap();
        let check = |store: &Store, party_id, items| {
            text(
                &store
                    .preview_invoice(InvoiceKind::Sales, &return_of(id, party_id, items))
                    .unwrap_err(),
            )
        };
        let at = |rate: &str| InvoiceItemInput {
            rate: Some(rate.into()),
            ..row(rice, "1")
        };
        assert_eq!(
            check(&store, customer, vec![at("100"), at("100")]),
            "Returns against SINV-1001 cannot exceed its value of 150.00."
        );
        assert_eq!(
            check(&store, customer, vec![at("120")]),
            "Row #1: Basmati Rice cannot be returned at more than it was sold for in SINV-1001."
        );
        assert_eq!(
            check(&store, customer, vec![row(rice, "3")]),
            "Returns of Basmati Rice exceed the quantity of 2 in SINV-1001."
        );
        assert_eq!(
            check(&store, other, vec![at("50")]),
            "A return must use the same party as the original invoice."
        );
        let draft = store
            .add_invoice(InvoiceKind::Sales, input(customer, vec![row(rice, "1")]))
            .unwrap();
        let err = store
            .preview_invoice(
                InvoiceKind::Sales,
                &return_of(draft.id.unwrap(), customer, vec![row(rice, "1")]),
            )
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Returns can only reference a submitted original invoice."
        );
        // A partial return leaves the rest to return.
        submitted(
            &mut store,
            InvoiceKind::Sales,
            return_of(id, customer, vec![at("50")]),
        );
        let left = store
            .draft_return(
                InvoiceKind::Sales,
                id,
                &ReturnRequest {
                    date: "2026-05-20".into(),
                    series: None,
                },
            )
            .unwrap();
        assert_eq!(left.items.len(), 1);
        assert_eq!(left.items[0].quantity, "-1");
    }
}
