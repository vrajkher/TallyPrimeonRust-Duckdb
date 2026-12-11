// Derived from Frappe Books (AGPL-3.0) frappe_books/accounting/payment.py
// (PaymentController, _validate_allocations, _validate_allocation, _realised_taxes,
// tax_share, _post_taxes, _post_writeoff, validate_payment_details,
// method_payment_account, payment_type_for) and frappe_books/accounting/settlement.py
// @953e9b4, modified: a submitted payment posts one receipt or payment voucher named
// after it; no POS counter account yet.

//! Payments (roadmap step 2.6): money received from customers or paid to suppliers,
//! allocated to their submitted invoices, which then show as Partly Paid or Paid.

use std::{collections::BTreeMap, str::FromStr};

use duckdb::{Connection, OptionalExt, Transaction, params};
use ot_core::{
    accounts::AccountType,
    doc::{DocStatus, ListStatus, StatusFacts, list_status},
    invoice::rounded,
    money::{Currency, Decimal},
    series::SeriesType,
};
use serde::{Deserialize, Serialize};

use crate::{
    chart::{chart_of, settings_of},
    payment_methods::MethodType,
    series::take_name,
    store::{
        Audit, Posting, PostingSide, Revision, Store, StoreError, ensure_open, ensure_unmatched,
        read_revision, required_text, save_revision, validated_date,
    },
};

/// Money comes in from customers and goes out to suppliers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentType {
    Receive,
    Pay,
}

impl PaymentType {
    fn key(self) -> &'static str {
        match self {
            Self::Receive => "receive",
            Self::Pay => "pay",
        }
    }

    fn from_key(key: &str) -> Self {
        if key == "pay" {
            Self::Pay
        } else {
            Self::Receive
        }
    }

    /// As Frappe's payment_type_for: money comes in for sales and goes out for
    /// purchases, and the other way on a return.
    fn for_invoice(kind: &str, is_return: bool) -> Self {
        if (kind == "sales") != is_return {
            Self::Receive
        } else {
            Self::Pay
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocationInput {
    pub invoice_id: i64,
    /// A decimal in the company currency; defaults to what the invoice owes.
    #[serde(default)]
    pub amount: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentInput {
    /// Defaults to the first invoice's party.
    #[serde(default)]
    pub party_id: Option<i64>,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Defaults from the first invoice, else the party's role.
    #[serde(default)]
    pub payment_type: Option<PaymentType>,
    #[serde(default)]
    pub series: Option<String>,
    /// The party's receivable or payable ledger.
    #[serde(default)]
    pub ledger_id: Option<i64>,
    pub payment_method_id: i64,
    /// The cash or bank ledger; defaults to the method's.
    #[serde(default)]
    pub payment_ledger_id: Option<i64>,
    /// A decimal in the company currency; defaults to the sum of the allocations.
    #[serde(default)]
    pub amount: Option<String>,
    /// Part of the amount written off instead of paid.
    #[serde(default)]
    pub writeoff: Option<String>,
    /// The cheque or transfer number; needed for anything but cash.
    #[serde(default)]
    pub reference_id: Option<String>,
    #[serde(default)]
    pub reference_date: Option<String>,
    #[serde(default)]
    pub clearance_date: Option<String>,
    #[serde(default)]
    pub allocations: Vec<AllocationInput>,
    #[serde(default)]
    pub revision: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Allocation {
    pub invoice_id: i64,
    pub invoice_name: String,
    /// `sales` or `purchase`.
    pub invoice_kind: String,
    pub amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PaymentTax {
    /// Where the tax is paid.
    pub ledger_id: i64,
    pub ledger_name: String,
    /// Where the invoice booked it.
    pub from_ledger_id: i64,
    pub from_ledger_name: String,
    pub amount: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Payment {
    /// Empty on a preview.
    pub id: Option<i64>,
    pub name: Option<String>,
    pub series: String,
    pub payment_type: PaymentType,
    pub party_id: i64,
    pub party_name: String,
    pub ledger_id: i64,
    pub ledger_name: String,
    pub payment_ledger_id: i64,
    pub payment_ledger_name: String,
    pub payment_method_id: i64,
    pub payment_method_name: String,
    pub date: String,
    pub reference_id: Option<String>,
    pub reference_date: Option<String>,
    pub clearance_date: Option<String>,
    pub amount: String,
    pub writeoff: String,
    /// The amount less the write-off: what actually moves through the cash or bank.
    pub amount_paid: String,
    pub allocations: Vec<Allocation>,
    pub taxes: Vec<PaymentTax>,
    pub docstatus: i32,
    /// Saved, Submitted or Cancelled.
    pub status: ListStatus,
    pub voucher_id: Option<i64>,
    pub revision: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PaymentFilter {
    #[serde(default)]
    pub party_id: Option<i64>,
    /// `receive` or `pay`.
    #[serde(default)]
    pub payment_type: Option<PaymentType>,
    /// Payments allocated to this invoice.
    #[serde(default)]
    pub invoice_id: Option<i64>,
    /// `draft`, `submitted` or `cancelled`.
    #[serde(default)]
    pub docstatus: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentAction {
    pub revision: i32,
    #[serde(default)]
    pub reason: Option<String>,
}

fn invalid(text: impl Into<String>) -> StoreError {
    StoreError::Invalid(text.into())
}

fn company(conn: &Connection) -> Result<Currency, StoreError> {
    Currency::new(&settings_of(conn)?.currency).map_err(|e| invalid(e.to_string()))
}

fn amount(text: &str, what: &str, precision: u32) -> Result<Decimal, StoreError> {
    Decimal::from_str(text.trim())
        .ok()
        .filter(|d| d.normalize().scale() <= precision && d.abs() < Decimal::from(10_i64.pow(15)))
        .ok_or_else(|| invalid(format!("{} is not a valid {what}.", text.trim())))
}

fn money(value: Decimal, precision: u32) -> String {
    let mut v = value.round_dp(precision);
    v.rescale(precision);
    v.to_string()
}

fn minor(value: Decimal, precision: u32) -> Result<i64, StoreError> {
    let mut v = value.round_dp(precision);
    v.rescale(precision);
    i64::try_from(v.mantissa()).map_err(|_| invalid("The payment amount is too large."))
}

fn optional_date(text: Option<&str>) -> Result<Option<String>, StoreError> {
    text.map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| validated_date(t).map(str::to_owned))
        .transpose()
}

/// A submitted invoice as a payment sees it.
struct InvoiceFacts {
    id: i64,
    name: String,
    kind: String,
    is_return: bool,
    party_id: i64,
    ledger_id: i64,
    docstatus: i32,
    base_grand_total: Decimal,
    outstanding: Decimal,
    exchange_rate: Decimal,
}

fn invoice_facts(conn: &Connection, id: i64) -> Result<InvoiceFacts, StoreError> {
    conn.query_row(
        "SELECT id, name, kind, party_id, ledger_id, docstatus, CAST(base_grand_total AS VARCHAR),
                CAST(outstanding AS VARCHAR), CAST(exchange_rate AS VARCHAR),
                return_against IS NOT NULL
         FROM invoices WHERE id = ?",
        params![id],
        |row| {
            let d = |t: String| Decimal::from_str(&t).unwrap_or_default();
            Ok(InvoiceFacts {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                is_return: row.get(9)?,
                party_id: row.get(3)?,
                ledger_id: row.get(4)?,
                docstatus: row.get(5)?,
                base_grand_total: d(row.get(6)?),
                outstanding: d(row.get(7)?),
                exchange_rate: d(row.get(8)?),
            })
        },
    )
    .optional()?
    .ok_or_else(|| invalid("Select a sales or purchase invoice reference."))
}

struct Draft {
    series: String,
    payment_type: PaymentType,
    party_id: i64,
    ledger_id: i64,
    payment_ledger_id: i64,
    payment_method_id: i64,
    date: String,
    reference_id: Option<String>,
    reference_date: Option<String>,
    clearance_date: Option<String>,
    amount: Decimal,
    writeoff: Decimal,
    /// Invoice and amount, merged by invoice.
    allocations: Vec<(InvoiceFacts, Decimal)>,
    /// (paid to, booked in, amount).
    taxes: Vec<(i64, i64, Decimal)>,
}

/// Each invoice tax ledger mapped to where its tax is paid, from the rows' taxes.
fn tax_payment_ledgers(
    conn: &Connection,
    invoice_id: i64,
) -> Result<BTreeMap<i64, i64>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT d.ledger_id, d.payment_ledger_id
         FROM invoice_items r JOIN tax_details d ON d.tax_id = r.tax_id
         WHERE r.invoice_id = ? AND d.payment_ledger_id IS NOT NULL
         ORDER BY d.ledger_id",
    )?;
    let pairs = statement
        .query_map(params![invoice_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    let mut map = BTreeMap::new();
    for (ledger, paid_to) in pairs {
        if *map.entry(ledger).or_insert(paid_to) != paid_to {
            let name: String = conn.query_row(
                "SELECT name FROM ledgers WHERE id = ?",
                params![ledger],
                |r| r.get(0),
            )?;
            return Err(invalid(format!(
                "Tax account {name} moves to more than one payment account."
            )));
        }
    }
    Ok(map)
}

/// As Frappe's tax_share: the base-currency part of an invoice tax that `amount`
/// settles after `paid`, shared so that partial payments add up to the full tax.
pub fn tax_share(
    tax: Decimal,
    exchange_rate: Decimal,
    total: Decimal,
    amount: Decimal,
    paid: Decimal,
    precision: u32,
) -> Decimal {
    if total.is_zero() {
        return Decimal::ZERO;
    }
    let base_tax = tax.abs() * exchange_rate;
    rounded(base_tax * (paid + amount) / total, precision)
        - rounded(base_tax * paid / total, precision)
}

fn realised_taxes(
    conn: &Connection,
    allocations: &[(InvoiceFacts, Decimal)],
    precision: u32,
) -> Result<Vec<(i64, i64, Decimal)>, StoreError> {
    let mut taxes: Vec<(i64, i64, Decimal)> = Vec::new();
    for (invoice, amount) in allocations {
        let paid_to = tax_payment_ledgers(conn, invoice.id)?;
        let total = invoice.base_grand_total.abs();
        if paid_to.is_empty() || total.is_zero() {
            continue;
        }
        let paid = total - invoice.outstanding.abs();
        let mut statement = conn.prepare(
            "SELECT ledger_id, CAST(amount AS VARCHAR) FROM invoice_taxes WHERE invoice_id = ? ORDER BY idx",
        )?;
        let rows = statement
            .query_map(params![invoice.id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        for (ledger, tax) in rows {
            let Some(&to) = paid_to.get(&ledger) else {
                continue;
            };
            let share = tax_share(
                Decimal::from_str(&tax).unwrap_or_default(),
                invoice.exchange_rate,
                total,
                *amount,
                paid,
                precision,
            );
            match taxes.iter_mut().find(|t| t.0 == to && t.1 == ledger) {
                Some(t) => t.2 += share,
                None => taxes.push((to, ledger, share)),
            }
        }
    }
    taxes.retain(|t| !t.2.is_zero());
    Ok(taxes)
}

fn prepare(
    conn: &Connection,
    input: &PaymentInput,
    saved_series: Option<&str>,
    for_submit: bool,
) -> Result<Draft, StoreError> {
    let settings = settings_of(conn)?;
    let currency = company(conn)?;
    let precision = u32::from(currency.precision());
    let chart = chart_of(conn)?;
    let date = validated_date(input.date.trim())?.to_owned();

    // Allocations, merged by invoice, as Frappe's _validate_allocations.
    let mut merged: Vec<(i64, Option<Decimal>)> = Vec::new();
    for row in &input.allocations {
        let value = row
            .amount
            .as_deref()
            .map(|t| amount(t, "allocated amount", precision))
            .transpose()?;
        if value.is_some_and(|v| v <= Decimal::ZERO) {
            return Err(invalid("Allocated amounts must be greater than zero."));
        }
        match merged.iter_mut().find(|(id, _)| *id == row.invoice_id) {
            Some((_, existing)) => {
                *existing = match (*existing, value) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => {
                        return Err(invalid("The same invoice is allocated twice."));
                    }
                }
            }
            None => merged.push((row.invoice_id, value)),
        }
    }
    let first = merged
        .first()
        .map(|(id, _)| invoice_facts(conn, *id))
        .transpose()?;

    let party_id = input
        .party_id
        .or(first.as_ref().map(|i| i.party_id))
        .ok_or_else(|| invalid("Choose the party who pays or is paid."))?;
    let (party_name, role, default_ledger): (String, String, Option<i64>) = conn
        .query_row(
            "SELECT name, role, default_ledger_id FROM parties WHERE id = ?",
            params![party_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| invalid("Choose an existing party."))?;
    let payment_type = input.payment_type.unwrap_or_else(|| match &first {
        Some(invoice) => PaymentType::for_invoice(&invoice.kind, invoice.is_return),
        None if role == "supplier" => PaymentType::Pay,
        None => PaymentType::Receive,
    });

    // As Frappe's _default_party_account: the party's ledger, else the invoice's,
    // else the company's.
    let ledger_id = input
        .ledger_id
        .or(default_ledger.filter(|_| role != "both"))
        .or(first.as_ref().map(|i| i.ledger_id))
        .or(match payment_type {
            PaymentType::Receive => settings.receivable_ledger_id,
            PaymentType::Pay => settings.payable_ledger_id,
        })
        .ok_or_else(|| invalid("Choose the party's receivable or payable account."))?;
    let ledger = chart
        .ledgers
        .iter()
        .find(|l| l.id == ledger_id)
        .ok_or_else(|| invalid("Choose an existing ledger."))?;
    let allowed: &[AccountType] = match role.as_str() {
        "customer" => &[AccountType::Receivable],
        "supplier" => &[AccountType::Payable],
        _ => &[AccountType::Receivable, AccountType::Payable],
    };
    if !ledger.effective_type.is_some_and(|t| allowed.contains(&t)) {
        let wanted = allowed
            .iter()
            .map(|t| t.label())
            .collect::<Vec<_>>()
            .join(" or ");
        return Err(invalid(format!(
            "Account must be of type {wanted}, but {} is not.",
            ledger.name
        )));
    }

    let (method_type, method_ledger, needs_clearance): (String, Option<i64>, bool) = conn
        .query_row(
            "SELECT method_type, ledger_id, requires_clearance_date FROM payment_methods WHERE id = ?",
            params![input.payment_method_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| invalid("Choose an existing payment method."))?;
    let method = MethodType::from_key(&method_type);
    // As Frappe's method_payment_account: the method's account, else the newest
    // ledger of its kind.
    let wanted = if method == MethodType::Cash {
        AccountType::Cash
    } else {
        AccountType::Bank
    };
    let payment_ledger_id = input
        .payment_ledger_id
        .or(method_ledger)
        .or(chart
            .ledgers
            .iter()
            .filter(|l| l.effective_type == Some(wanted))
            .map(|l| l.id)
            .max())
        .ok_or_else(|| {
            invalid(format!(
                "Choose a {} account to pay through.",
                wanted.label()
            ))
        })?;
    let payment_ledger = chart
        .ledgers
        .iter()
        .find(|l| l.id == payment_ledger_id)
        .ok_or_else(|| invalid("Choose an existing ledger."))?;
    let kinds = method.account_types();
    if !payment_ledger
        .effective_type
        .is_some_and(|t| kinds.contains(&t))
    {
        let wanted = kinds
            .iter()
            .map(|t| t.label())
            .collect::<Vec<_>>()
            .join(" or ");
        return Err(invalid(format!(
            "Account must be of type {wanted}, but {} is not.",
            payment_ledger.name
        )));
    }
    if ledger_id == payment_ledger_id {
        return Err(invalid("The From and To accounts cannot be the same."));
    }

    let reference_id = input
        .reference_id
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| required_text(t, "Reference", 140).map(str::to_owned))
        .transpose()?;
    let clearance_date = optional_date(input.clearance_date.as_deref())?;
    // As Frappe's validate_payment_details.
    if method != MethodType::Cash && reference_id.is_none() {
        return Err(invalid("Please enter a reference number."));
    }
    if needs_clearance && clearance_date.is_none() {
        return Err(invalid("Please select a clearance date."));
    }
    let reference_date = optional_date(input.reference_date.as_deref())?;

    let mut allocations = Vec::with_capacity(merged.len());
    for (id, value) in merged {
        let invoice = invoice_facts(conn, id)?;
        if invoice.docstatus != 1 {
            return Err(invalid(format!(
                "Submit invoice {} before allocating a payment to it.",
                invoice.name
            )));
        }
        if invoice.party_id != party_id {
            return Err(invalid(format!(
                "Invoice {} does not belong to party {party_name}.",
                invoice.name
            )));
        }
        let due = invoice.outstanding.abs();
        let value = value.unwrap_or(due);
        if value > due {
            return Err(invalid(format!(
                "Allocated amount exceeds the outstanding amount of {}.",
                invoice.name
            )));
        }
        if value < due && !settings.enable_partial_payment {
            return Err(invalid(format!(
                "Enable partial payments to pay less than the outstanding amount of {}.",
                invoice.name
            )));
        }
        let wanted = PaymentType::for_invoice(&invoice.kind, invoice.is_return);
        if wanted != payment_type {
            return Err(invalid(format!(
                "A payment for {} must be a {} payment.",
                invoice.name,
                match wanted {
                    PaymentType::Receive => "Receive",
                    PaymentType::Pay => "Pay",
                }
            )));
        }
        if value.is_zero() {
            return Err(invalid(format!(
                "{} has nothing left to pay.",
                invoice.name
            )));
        }
        allocations.push((invoice, value));
    }
    let allocated: Decimal = allocations.iter().map(|(_, a)| *a).sum();
    let amount_total = match &input.amount {
        Some(text) => amount(text, "amount", precision)?,
        None => allocated,
    };
    if amount_total <= Decimal::ZERO {
        return Err(invalid("Payment amount must be greater than zero."));
    }
    let writeoff = input
        .writeoff
        .as_deref()
        .map(|t| amount(t, "write-off", precision))
        .transpose()?
        .unwrap_or_default();
    if writeoff < Decimal::ZERO || writeoff > amount_total {
        return Err(invalid(
            "Write-off must be between zero and the payment amount.",
        ));
    }
    if !writeoff.is_zero() && settings.write_off_ledger_id.is_none() {
        return Err(invalid("Set a write-off account in Accounting Settings."));
    }
    if allocated > amount_total {
        return Err(invalid(
            "Payment allocations cannot exceed the settled amount, including the write-off.",
        ));
    }
    let taxes = realised_taxes(conn, &allocations, precision)?;

    let series = match (saved_series, input.series.as_deref()) {
        (Some(saved), Some(asked)) if saved != asked.trim() => {
            return Err(invalid("The number series cannot be changed once saved."));
        }
        (Some(saved), _) => saved.to_owned(),
        (None, Some(asked)) => {
            let asked = asked.trim().to_owned();
            let ok: bool = conn.query_row(
                "SELECT COUNT(*) > 0 FROM number_series WHERE prefix = ? AND reference_type = ?",
                params![asked, SeriesType::Payment.key()],
                |row| row.get(0),
            )?;
            if !ok {
                return Err(invalid(format!(
                    "{asked} is not a number series for payments."
                )));
            }
            asked
        }
        (None, None) => conn
            .query_row(
                "SELECT prefix FROM number_series WHERE reference_type = ? AND is_default",
                params![SeriesType::Payment.key()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| invalid("There is no default number series for payments."))?,
    };
    let _ = for_submit;
    Ok(Draft {
        series,
        payment_type,
        party_id,
        ledger_id,
        payment_ledger_id,
        payment_method_id: input.payment_method_id,
        date,
        reference_id,
        reference_date,
        clearance_date,
        amount: amount_total,
        writeoff,
        allocations,
        taxes,
    })
}

fn names(conn: &Connection, table: &str, id: i64) -> Result<String, StoreError> {
    Ok(conn
        .query_row(
            &format!("SELECT name FROM {table} WHERE id = ?"),
            params![id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

fn present(conn: &Connection, draft: &Draft) -> Result<Payment, StoreError> {
    let precision = u32::from(company(conn)?.precision());
    Ok(Payment {
        id: None,
        name: None,
        series: draft.series.clone(),
        payment_type: draft.payment_type,
        party_id: draft.party_id,
        party_name: names(conn, "parties", draft.party_id)?,
        ledger_id: draft.ledger_id,
        ledger_name: names(conn, "ledgers", draft.ledger_id)?,
        payment_ledger_id: draft.payment_ledger_id,
        payment_ledger_name: names(conn, "ledgers", draft.payment_ledger_id)?,
        payment_method_id: draft.payment_method_id,
        payment_method_name: names(conn, "payment_methods", draft.payment_method_id)?,
        date: draft.date.clone(),
        reference_id: draft.reference_id.clone(),
        reference_date: draft.reference_date.clone(),
        clearance_date: draft.clearance_date.clone(),
        amount: money(draft.amount, precision),
        writeoff: money(draft.writeoff, precision),
        amount_paid: money(draft.amount - draft.writeoff, precision),
        allocations: draft
            .allocations
            .iter()
            .map(|(invoice, value)| Allocation {
                invoice_id: invoice.id,
                invoice_name: invoice.name.clone(),
                invoice_kind: invoice.kind.clone(),
                amount: money(*value, precision),
            })
            .collect(),
        taxes: draft
            .taxes
            .iter()
            .map(|(to, from, value)| {
                Ok(PaymentTax {
                    ledger_id: *to,
                    ledger_name: names(conn, "ledgers", *to)?,
                    from_ledger_id: *from,
                    from_ledger_name: names(conn, "ledgers", *from)?,
                    amount: money(*value, precision),
                })
            })
            .collect::<Result<_, StoreError>>()?,
        docstatus: 0,
        status: ListStatus::Saved,
        voucher_id: None,
        revision: 0,
    })
}

fn write(tx: &Transaction<'_>, id: i64, draft: &Draft) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE payments SET payment_type = ?, party_id = ?, ledger_id = ?, payment_ledger_id = ?,
            payment_method_id = ?, payment_date = CAST(? AS DATE), reference_id = ?,
            reference_date = CAST(? AS DATE), clearance_date = CAST(? AS DATE),
            amount = CAST(? AS DECIMAL(24, 6)), writeoff = CAST(? AS DECIMAL(24, 6))
         WHERE id = ?",
        params![
            draft.payment_type.key(),
            draft.party_id,
            draft.ledger_id,
            draft.payment_ledger_id,
            draft.payment_method_id,
            draft.date,
            draft.reference_id,
            draft.reference_date,
            draft.clearance_date,
            draft.amount.to_string(),
            draft.writeoff.to_string(),
            id
        ],
    )?;
    tx.execute(
        "DELETE FROM payment_allocations WHERE payment_id = ?",
        params![id],
    )?;
    tx.execute(
        "DELETE FROM payment_taxes WHERE payment_id = ?",
        params![id],
    )?;
    for (idx, (invoice, value)) in (1i32..).zip(&draft.allocations) {
        tx.execute(
            "INSERT INTO payment_allocations (payment_id, idx, invoice_id, amount)
             VALUES (?, ?, ?, CAST(? AS DECIMAL(24, 6)))",
            params![id, idx, invoice.id, value.to_string()],
        )?;
    }
    for (idx, (to, from, value)) in (1i32..).zip(&draft.taxes) {
        tx.execute(
            "INSERT INTO payment_taxes (payment_id, idx, ledger_id, from_ledger_id, amount)
             VALUES (?, ?, ?, ?, CAST(? AS DECIMAL(24, 6)))",
            params![id, idx, to, from, value.to_string()],
        )?;
    }
    Ok(())
}

const HEADER: &str = "
    SELECT p.id, p.name, p.series, p.payment_type, p.party_id, pa.name, p.ledger_id, l.name,
           p.payment_ledger_id, pl.name, p.payment_method_id, m.name,
           CAST(p.payment_date AS VARCHAR), p.reference_id, CAST(p.reference_date AS VARCHAR),
           CAST(p.clearance_date AS VARCHAR), CAST(p.amount AS VARCHAR),
           CAST(p.writeoff AS VARCHAR), p.docstatus, p.voucher_id, p.revision
    FROM payments p
    LEFT JOIN parties pa ON pa.id = p.party_id
    LEFT JOIN ledgers l ON l.id = p.ledger_id
    LEFT JOIN ledgers pl ON pl.id = p.payment_ledger_id
    LEFT JOIN payment_methods m ON m.id = p.payment_method_id";

fn read_header(row: &duckdb::Row<'_>) -> duckdb::Result<Payment> {
    let opt = |v: Option<String>| v.unwrap_or_default();
    Ok(Payment {
        id: Some(row.get(0)?),
        name: Some(row.get(1)?),
        series: row.get(2)?,
        payment_type: PaymentType::from_key(&row.get::<_, String>(3)?),
        party_id: row.get(4)?,
        party_name: opt(row.get(5)?),
        ledger_id: row.get(6)?,
        ledger_name: opt(row.get(7)?),
        payment_ledger_id: row.get(8)?,
        payment_ledger_name: opt(row.get(9)?),
        payment_method_id: row.get(10)?,
        payment_method_name: opt(row.get(11)?),
        date: row.get(12)?,
        reference_id: row.get(13)?,
        reference_date: row.get(14)?,
        clearance_date: row.get(15)?,
        amount: row.get(16)?,
        writeoff: row.get(17)?,
        amount_paid: String::new(),
        allocations: vec![],
        taxes: vec![],
        docstatus: row.get(18)?,
        status: ListStatus::Saved,
        voucher_id: row.get(19)?,
        revision: row.get(20)?,
    })
}

fn finish(payment: &mut Payment, precision: u32) {
    let d = |t: &str| Decimal::from_str(t).unwrap_or_default();
    let (total, writeoff) = (d(&payment.amount), d(&payment.writeoff));
    payment.amount = money(total, precision);
    payment.writeoff = money(writeoff, precision);
    payment.amount_paid = money(total - writeoff, precision);
    payment.status = list_status(
        DocStatus::from_i32(payment.docstatus).unwrap_or(DocStatus::Draft),
        false,
        &StatusFacts::Other { is_returned: false },
    );
}

fn get(conn: &Connection, id: i64) -> Result<Payment, StoreError> {
    let mut payment = conn
        .query_row(
            &format!("{HEADER} WHERE p.id = ?"),
            params![id],
            read_header,
        )
        .optional()?
        .ok_or_else(|| StoreError::Missing("Payment not found.".into()))?;
    let precision = u32::from(company(conn)?.precision());
    let mut statement = conn.prepare(
        "SELECT a.invoice_id, i.name, i.kind, CAST(a.amount AS VARCHAR)
         FROM payment_allocations a LEFT JOIN invoices i ON i.id = a.invoice_id
         WHERE a.payment_id = ? ORDER BY a.idx",
    )?;
    payment.allocations = statement
        .query_map(params![id], |row| {
            Ok(Allocation {
                invoice_id: row.get(0)?,
                invoice_name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                invoice_kind: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                amount: money(
                    Decimal::from_str(&row.get::<_, String>(3)?).unwrap_or_default(),
                    precision,
                ),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    let mut statement = conn.prepare(
        "SELECT t.ledger_id, l.name, t.from_ledger_id, f.name, CAST(t.amount AS VARCHAR)
         FROM payment_taxes t
         LEFT JOIN ledgers l ON l.id = t.ledger_id
         LEFT JOIN ledgers f ON f.id = t.from_ledger_id
         WHERE t.payment_id = ? ORDER BY t.idx",
    )?;
    payment.taxes = statement
        .query_map(params![id], |row| {
            Ok(PaymentTax {
                ledger_id: row.get(0)?,
                ledger_name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                from_ledger_id: row.get(2)?,
                from_ledger_name: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                amount: money(
                    Decimal::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                    precision,
                ),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    finish(&mut payment, precision);
    Ok(payment)
}

fn check_revision(current: &Payment, revision: Option<i32>) -> Result<(), StoreError> {
    match revision {
        Some(r) if r == current.revision => Ok(()),
        Some(_) => Err(StoreError::Conflict(format!(
            "{} was changed by someone else. Reload it and try again.",
            current.name.as_deref().unwrap_or("The payment")
        ))),
        None => Err(invalid("Send the revision you are changing.")),
    }
}

/// The input that would save a stored payment again, to re-check it on submit.
fn input_of(conn: &Connection, payment: &Payment) -> Result<PaymentInput, StoreError> {
    let mut statement = conn.prepare(
        "SELECT invoice_id, CAST(amount AS VARCHAR) FROM payment_allocations
         WHERE payment_id = ? ORDER BY idx",
    )?;
    let allocations = statement
        .query_map(params![payment.id], |row| {
            Ok(AllocationInput {
                invoice_id: row.get(0)?,
                amount: Some(row.get(1)?),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    Ok(PaymentInput {
        party_id: Some(payment.party_id),
        date: payment.date.clone(),
        payment_type: Some(payment.payment_type),
        series: Some(payment.series.clone()),
        ledger_id: Some(payment.ledger_id),
        payment_method_id: payment.payment_method_id,
        payment_ledger_id: Some(payment.payment_ledger_id),
        amount: Some(payment.amount.clone()),
        writeoff: Some(payment.writeoff.clone()),
        reference_id: payment.reference_id.clone(),
        reference_date: payment.reference_date.clone(),
        clearance_date: payment.clearance_date.clone(),
        allocations,
        revision: Some(payment.revision),
    })
}

/// Settles each allocated invoice by its amount, or takes it back. A return owes its
/// amount back as a negative outstanding, so a payment raises it, as Frappe's `signed`.
fn settle(tx: &Transaction<'_>, payment_id: i64, reverse: bool) -> Result<(), StoreError> {
    let sign = if reverse { "+" } else { "-" };
    tx.execute(
        &format!(
            "UPDATE invoices SET outstanding = outstanding {sign}
                 (CASE WHEN return_against IS NULL THEN 1 ELSE -1 END) * (
                 SELECT SUM(a.amount) FROM payment_allocations a
                 WHERE a.payment_id = ? AND a.invoice_id = invoices.id)
             WHERE id IN (SELECT invoice_id FROM payment_allocations WHERE payment_id = ?)"
        ),
        params![payment_id, payment_id],
    )?;
    Ok(())
}

impl Store {
    /// What saving `input` would store, without saving or taking a number.
    pub fn preview_payment(&self, input: &PaymentInput) -> Result<Payment, StoreError> {
        let draft = prepare(&self.connection, input, None, false)?;
        present(&self.connection, &draft)
    }

    pub fn payments(&self, filter: &PaymentFilter) -> Result<Vec<Payment>, StoreError> {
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
        let q = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", q.to_lowercase()));
        let kind = filter.payment_type.map(PaymentType::key);
        let mut statement = self.connection.prepare(&format!(
            "{HEADER}
             WHERE (? IS NULL OR p.party_id = ?)
               AND (? IS NULL OR p.payment_type = ?)
               AND (? IS NULL OR p.docstatus = ?)
               AND (? IS NULL OR p.id IN (SELECT payment_id FROM payment_allocations WHERE invoice_id = ?))
               AND (? IS NULL OR lower(p.name) LIKE ? OR lower(pa.name) LIKE ?
                    OR lower(COALESCE(p.reference_id, '')) LIKE ?)
             ORDER BY p.payment_date DESC, p.id DESC
             LIMIT 500"
        ))?;
        let mut rows = statement
            .query_map(
                params![
                    filter.party_id,
                    filter.party_id,
                    kind,
                    kind,
                    docstatus,
                    docstatus,
                    filter.invoice_id,
                    filter.invoice_id,
                    q,
                    q,
                    q,
                    q
                ],
                read_header,
            )?
            .collect::<duckdb::Result<Vec<_>>>()?;
        let precision = u32::from(company(&self.connection)?.precision());
        for payment in &mut rows {
            finish(payment, precision);
        }
        Ok(rows)
    }

    pub fn payment(&self, id: i64) -> Result<Payment, StoreError> {
        get(&self.connection, id)
    }

    /// Saves a draft payment, taking its number from the series.
    pub fn add_payment(&mut self, input: PaymentInput) -> Result<Payment, StoreError> {
        let tx = self.connection.transaction()?;
        let draft = prepare(&tx, &input, None, false)?;
        let name = take_name(&tx, SeriesType::Payment, Some(&draft.series))?;
        let id: i64 = tx.query_row(
            "INSERT INTO payments (name, series, payment_type, party_id, ledger_id, payment_ledger_id,
                payment_method_id, payment_date, amount, writeoff)
             VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS DATE), 0, 0) RETURNING id",
            params![
                name,
                draft.series,
                draft.payment_type.key(),
                draft.party_id,
                draft.ledger_id,
                draft.payment_ledger_id,
                draft.payment_method_id,
                draft.date
            ],
            |row| row.get(0),
        )?;
        write(&tx, id, &draft)?;
        let payment = get(&tx, id)?;
        tx.commit()?;
        Ok(payment)
    }

    /// Replaces a draft payment.
    pub fn update_payment(&mut self, id: i64, input: PaymentInput) -> Result<Payment, StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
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
        let draft = prepare(&tx, &input, Some(&current.series), false)?;
        write(&tx, id, &draft)?;
        tx.execute(
            "UPDATE payments SET revision = revision + 1 WHERE id = ?",
            params![id],
        )?;
        let payment = get(&tx, id)?;
        tx.commit()?;
        Ok(payment)
    }

    pub fn delete_payment(&mut self, id: i64) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        if current.docstatus != 0 {
            return Err(StoreError::Conflict(format!(
                "Only draft payments can be deleted. Cancel {} instead.",
                current.name.as_deref().unwrap_or_default()
            )));
        }
        tx.execute(
            "DELETE FROM payment_allocations WHERE payment_id = ?",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM payment_taxes WHERE payment_id = ?",
            params![id],
        )?;
        tx.execute("DELETE FROM payments WHERE id = ?", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// Submits a draft: checks it again against what its invoices owe now, posts it,
    /// and settles the invoices.
    pub fn submit_payment(
        &mut self,
        id: i64,
        action: &PaymentAction,
        actor: &str,
    ) -> Result<Payment, StoreError> {
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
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
        let draft = prepare(&tx, &input_of(&tx, &current)?, Some(&current.series), true)?;
        // The taxes realised depend on what was paid before; save them as now.
        write(&tx, id, &draft)?;
        ensure_open(&tx, &draft.date)?;
        let settings = settings_of(&tx)?;
        let precision = u32::from(company(&tx)?.precision());
        let paid = draft.amount - draft.writeoff;
        let line =
            |ledger_id: i64, side: PostingSide, value: Decimal| -> Result<Posting, StoreError> {
                Ok(Posting {
                    ledger_id,
                    side,
                    amount: minor(value, precision)?,
                    narration: String::new(),
                    allocations: vec![],
                })
            };
        // As Frappe's PaymentController.on_submit, _post_taxes and _post_writeoff.
        let (money_side, party_side) = match draft.payment_type {
            PaymentType::Receive => (PostingSide::Debit, PostingSide::Credit),
            PaymentType::Pay => (PostingSide::Credit, PostingSide::Debit),
        };
        let mut postings = Vec::new();
        if !paid.is_zero() {
            postings.push(line(draft.payment_ledger_id, money_side, paid)?);
        }
        postings.push(line(draft.ledger_id, party_side, draft.amount)?);
        if !draft.writeoff.is_zero() {
            let writeoff_ledger = settings
                .write_off_ledger_id
                .ok_or_else(|| invalid("Set a write-off account in Accounting Settings."))?;
            postings.push(line(writeoff_ledger, money_side, draft.writeoff)?);
        }
        for (to, from, value) in &draft.taxes {
            postings.push(line(*from, money_side, *value)?);
            postings.push(line(*to, party_side, *value)?);
        }
        let (kind, type_name) = match draft.payment_type {
            PaymentType::Receive => ("receipt", "Receipt"),
            PaymentType::Pay => ("payment", "Payment"),
        };
        let voucher_id: i64 = tx.query_row(
            "INSERT INTO book_vouchers (kind, local_number)
             SELECT ?, COALESCE(MAX(local_number), 0) + 1 FROM book_vouchers WHERE kind = ?
             RETURNING id",
            params![kind, kind],
            |row| row.get(0),
        )?;
        let name = current.name.clone().unwrap_or_default();
        let narration = draft
            .allocations
            .iter()
            .map(|(invoice, _)| invoice.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        save_revision(
            &tx,
            voucher_id,
            1,
            None,
            &Revision {
                code: name,
                type_name: type_name.to_owned(),
                series: current.series.clone(),
                date: draft.date.clone(),
                status: "posted".into(),
                cash_ledger_id: Some(draft.payment_ledger_id),
                reference: draft
                    .reference_id
                    .clone()
                    .unwrap_or_else(|| current.party_name.clone()),
                narration,
                source_revision: None,
                postings,
            },
            Audit {
                actor,
                action: "posted",
                reason: "",
            },
        )?;
        settle(&tx, id, false)?;
        tx.execute(
            "UPDATE payments SET docstatus = 1, voucher_id = ?, revision = revision + 1 WHERE id = ?",
            params![voucher_id, id],
        )?;
        let payment = get(&tx, id)?;
        tx.commit()?;
        Ok(payment)
    }

    /// Cancels a submitted payment and its voucher; its invoices owe the amounts again.
    pub fn cancel_payment(
        &mut self,
        id: i64,
        action: &PaymentAction,
        actor: &str,
    ) -> Result<Payment, StoreError> {
        let reason = required_text(action.reason.as_deref().unwrap_or_default(), "Reason", 500)?;
        let tx = self.connection.transaction()?;
        let current = get(&tx, id)?;
        check_revision(&current, Some(action.revision))?;
        let name = current.name.clone().unwrap_or_default();
        if current.docstatus != 1 {
            return Err(StoreError::Conflict(format!(
                "Only submitted payments can be cancelled, and {name} is not."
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
        ensure_unmatched(&tx, voucher_id, version)?;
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
        settle(&tx, id, true)?;
        tx.execute(
            "UPDATE payments SET docstatus = 2, revision = revision + 1 WHERE id = ?",
            params![id],
        )?;
        let payment = get(&tx, id)?;
        tx.commit()?;
        Ok(payment)
    }
}

/// The payment that posted a voucher, if any.
pub(crate) fn payment_of_voucher(
    conn: &Connection,
    voucher_id: i64,
) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT name FROM payments WHERE voucher_id = ?",
            params![voucher_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chart::{CompanySetup, SettingsUpdate},
        invoices::{InvoiceAction, InvoiceInput, InvoiceItemInput, InvoiceKind},
        items::ItemInput,
        parties::{PartyInput, PartyRole},
        reports::Period,
    };
    use chrono::NaiveDate;

    fn text(err: &StoreError) -> String {
        match err {
            StoreError::Invalid(m) | StoreError::Conflict(m) | StoreError::Missing(m) => m.clone(),
            other => format!("{other:?}"),
        }
    }

    struct Book {
        store: Store,
        customer: i64,
        supplier: i64,
        rice: i64,
        cash: i64,
        bank: i64,
    }

    fn book() -> Book {
        let mut store = Store::open_in_memory().unwrap();
        let setup: CompanySetup = serde_json::from_value(serde_json::json!({
            "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
        }))
        .unwrap();
        store
            .setup_company(setup, NaiveDate::from_ymd_opt(2026, 4, 1).unwrap())
            .unwrap();
        let party = |store: &mut Store, name: &str, role| {
            store
                .add_party(PartyInput {
                    name: name.into(),
                    role,
                    ..Default::default()
                })
                .unwrap()
                .id
        };
        let customer = party(&mut store, "Asha Stores", PartyRole::Customer);
        let supplier = party(&mut store, "Mehta Mills", PartyRole::Supplier);
        let rice = store
            .add_item(ItemInput {
                name: "Basmati Rice".into(),
                rate: Some("100".into()),
                ..Default::default()
            })
            .unwrap()
            .id;
        let methods = store.payment_methods().unwrap();
        let cash = methods.iter().find(|m| m.name == "Cash").unwrap().id;
        let bank = methods.iter().find(|m| m.name == "Bank").unwrap().id;
        Book {
            store,
            customer,
            supplier,
            rice,
            cash,
            bank,
        }
    }

    fn invoice(book: &mut Book, kind: InvoiceKind, party: fn(&Book) -> i64, quantity: &str) -> i64 {
        let party = party(book);
        let draft = book
            .store
            .add_invoice(
                kind,
                InvoiceInput {
                    party_id: party,
                    date: "2026-05-10".into(),
                    items: vec![InvoiceItemInput {
                        item_id: book.rice,
                        quantity: Some(quantity.into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let id = draft.id.unwrap();
        book.store
            .submit_invoice(
                kind,
                id,
                &InvoiceAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap();
        id
    }

    fn pay(book: &Book, invoice_id: i64, amount: Option<&str>) -> PaymentInput {
        PaymentInput {
            date: "2026-05-20".into(),
            payment_method_id: book.cash,
            allocations: vec![AllocationInput {
                invoice_id,
                amount: amount.map(str::to_owned),
            }],
            ..Default::default()
        }
    }

    fn balance(store: &Store, ledger: &str) -> (String, String) {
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
            .find(|r| r["ledger"] == ledger)
            .map(|r| {
                (
                    r["debit_paise"].as_str().unwrap().to_owned(),
                    r["credit_paise"].as_str().unwrap().to_owned(),
                )
            })
            .unwrap_or_default()
    }

    fn submit(book: &mut Book, input: PaymentInput) -> Payment {
        let draft = book.store.add_payment(input).unwrap();
        book.store
            .submit_payment(
                draft.id.unwrap(),
                &PaymentAction {
                    revision: draft.revision,
                    reason: None,
                },
                "tester",
            )
            .unwrap()
    }

    // Ported from test_payment_allocates_and_cancel_restores_invoice.
    #[test]
    fn a_payment_settles_its_invoice_and_cancel_restores_it() {
        let mut book = book();
        let invoice_id = invoice(&mut book, InvoiceKind::Sales, |b| b.customer, "2");
        let payment = {
            let input = pay(&book, invoice_id, None);
            submit(&mut book, input)
        };
        assert_eq!(payment.name.as_deref(), Some("PAY-1001"));
        assert_eq!(payment.payment_type, PaymentType::Receive);
        assert_eq!(payment.amount, "200.00");
        assert_eq!(payment.ledger_name, "Debtors");
        assert_eq!(payment.status, ListStatus::Submitted);
        let settled = book.store.invoice(InvoiceKind::Sales, invoice_id).unwrap();
        assert_eq!(settled.outstanding, "0.00");
        assert_eq!(settled.status, ListStatus::Paid);
        assert_eq!(
            balance(&book.store, "Debtors"),
            ("20000".into(), "20000".into())
        );
        assert_eq!(balance(&book.store, "Cash").0, "20000");

        // A paid invoice cannot be cancelled while its payment stands.
        let err = book
            .store
            .cancel_invoice(
                InvoiceKind::Sales,
                invoice_id,
                &InvoiceAction {
                    revision: settled.revision,
                    reason: Some("x".into()),
                },
                "tester",
            )
            .unwrap_err();
        assert!(text(&err).contains("has payments"), "{err:?}");

        book.store
            .cancel_payment(
                payment.id.unwrap(),
                &PaymentAction {
                    revision: payment.revision,
                    reason: Some("Cheque bounced".into()),
                },
                "tester",
            )
            .unwrap();
        let reopened = book.store.invoice(InvoiceKind::Sales, invoice_id).unwrap();
        assert_eq!(reopened.outstanding, "200.00");
        assert_eq!(reopened.status, ListStatus::Unpaid);
        assert_eq!(balance(&book.store, "Debtors").0, "20000");
    }

    // Ported from test_pay_credits_cash_and_debits_payable.
    #[test]
    fn paying_a_supplier_credits_cash_and_debits_payable() {
        let mut book = book();
        let invoice_id = invoice(&mut book, InvoiceKind::Purchase, |b| b.supplier, "3");
        let payment = {
            let input = pay(&book, invoice_id, None);
            submit(&mut book, input)
        };
        assert_eq!(payment.payment_type, PaymentType::Pay);
        assert_eq!(payment.ledger_name, "Creditors");
        assert_eq!(
            balance(&book.store, "Creditors"),
            ("30000".into(), "30000".into())
        );
        assert_eq!(balance(&book.store, "Cash").1, "30000");
    }

    // Ported from test_payment_requires_submitted_invoice_of_same_party,
    // test_payment_type_must_match_the_invoice, test_partial_payment_needs_the_setting
    // and test_payment_method_requirements.
    #[test]
    fn allocations_follow_frappes_rules() {
        let mut book = book();
        let sale = invoice(&mut book, InvoiceKind::Sales, |b| b.customer, "2");
        let mut other = pay(&book, sale, None);
        other.party_id = Some(book.supplier);
        let err = book.store.preview_payment(&other).unwrap_err();
        assert_eq!(
            text(&err),
            "Invoice SINV-1001 does not belong to party Mehta Mills."
        );

        let mut wrong_type = pay(&book, sale, None);
        wrong_type.payment_type = Some(PaymentType::Pay);
        let err = book.store.preview_payment(&wrong_type).unwrap_err();
        assert_eq!(
            text(&err),
            "A payment for SINV-1001 must be a Receive payment."
        );

        let err = book
            .store
            .preview_payment(&pay(&book, sale, Some("50")))
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Enable partial payments to pay less than the outstanding amount of SINV-1001."
        );
        let err = book
            .store
            .preview_payment(&pay(&book, sale, Some("250")))
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Allocated amount exceeds the outstanding amount of SINV-1001."
        );

        let mut by_bank = pay(&book, sale, None);
        by_bank.payment_method_id = book.bank;
        let err = book.store.preview_payment(&by_bank).unwrap_err();
        assert_eq!(text(&err), "Please enter a reference number.");
        by_bank.reference_id = Some("CHQ 004512".into());
        let preview = book.store.preview_payment(&by_bank).unwrap();
        assert_eq!(preview.payment_ledger_name, "HDFC Bank");
        assert_eq!(preview.name, None);

        let mut twice = pay(&book, sale, Some("100"));
        twice.allocations.push(AllocationInput {
            invoice_id: sale,
            amount: None,
        });
        let err = book.store.preview_payment(&twice).unwrap_err();
        assert_eq!(text(&err), "The same invoice is allocated twice.");

        let draft_invoice = book
            .store
            .add_invoice(
                InvoiceKind::Sales,
                InvoiceInput {
                    party_id: book.customer,
                    date: "2026-05-10".into(),
                    items: vec![InvoiceItemInput {
                        item_id: book.rice,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let err = book
            .store
            .preview_payment(&pay(&book, draft_invoice.id.unwrap(), None))
            .unwrap_err();
        assert_eq!(
            text(&err),
            "Submit invoice SINV-1002 before allocating a payment to it."
        );
    }

    #[test]
    fn partial_payments_add_up_to_paid() {
        let mut book = book();
        book.store
            .update_accounting_settings(SettingsUpdate {
                enable_partial_payment: Some(true),
                ..Default::default()
            })
            .unwrap();
        let sale = invoice(&mut book, InvoiceKind::Sales, |b| b.customer, "2");
        {
            let input = pay(&book, sale, Some("50"));
            submit(&mut book, input)
        };
        let part = book.store.invoice(InvoiceKind::Sales, sale).unwrap();
        assert_eq!(part.outstanding, "150.00");
        assert_eq!(part.status, ListStatus::PartlyPaid);
        // A second payment allocates what is left by default.
        {
            let input = pay(&book, sale, None);
            submit(&mut book, input)
        };
        let paid = book.store.invoice(InvoiceKind::Sales, sale).unwrap();
        assert_eq!(paid.status, ListStatus::Paid);
        let listed = book
            .store
            .payments(&PaymentFilter {
                invoice_id: Some(sale),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 2);
    }

    #[test]
    fn a_writeoff_settles_the_rest() {
        let mut book = book();
        let sale = invoice(&mut book, InvoiceKind::Sales, |b| b.customer, "2");
        let mut input = pay(&book, sale, None);
        input.writeoff = Some("0.50".into());
        let payment = submit(&mut book, input);
        assert_eq!(payment.amount_paid, "199.50");
        let settled = book.store.invoice(InvoiceKind::Sales, sale).unwrap();
        assert_eq!(settled.status, ListStatus::Paid);
        assert_eq!(balance(&book.store, "Cash").0, "19950");
    }

    // Ported from test_server_builds_the_realised_tax_rows: tax_share splits a tax
    // across partial payments so that the parts add up to the whole.
    #[test]
    fn tax_shares_add_up_across_partial_payments() {
        let d = |t: &str| Decimal::from_str(t).unwrap();
        let (tax, total) = (d("18"), d("118"));
        let first = tax_share(tax, Decimal::ONE, total, d("33.33"), Decimal::ZERO, 2);
        let second = tax_share(tax, Decimal::ONE, total, d("84.67"), d("33.33"), 2);
        assert_eq!(first, d("5.08"));
        assert_eq!(first + second, tax);
    }
}
