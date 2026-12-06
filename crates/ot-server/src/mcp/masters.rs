//! MCP tools for the Level 1 masters (roadmap A1.1): parties, items, taxes, payment
//! terms, cost centres, number series, payment methods, exchange rates, fiscal years
//! and the chart of accounts. Each tool mirrors one `/api/v1` route and is checked
//! against that route's rule, as the catalogue tools are. Tools that change the book
//! only add or update records; deleting stays with people.

use axum::http::Method;
use serde_json::{Map, Value, json};

use super::{ToolFailure, decode, id_of, take, to_value, window};
use crate::db::Database;

/// A master tool: what it is called, what it mirrors, and its input schema.
pub struct MasterTool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub method: Method,
    pub path: &'static str,
    pub write: bool,
    pub schema: fn() -> Value,
}

fn no_args() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

fn paged(extra: Value) -> Value {
    let mut properties = json!({
        "offset": {"type": "integer", "minimum": 0, "description": "Rows to skip."},
        "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Rows to return (default 25)."}
    });
    if let (Some(base), Some(more)) = (properties.as_object_mut(), extra.as_object()) {
        base.extend(more.clone());
    }
    json!({"type": "object", "properties": properties, "additionalProperties": false})
}

/// A record as the REST route takes it; the store checks every field and explains
/// what is wrong.
fn record(required: &[&str], properties: Value) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": true
    })
}

fn party_fields() -> Value {
    json!({
        "name": {"type": "string"},
        "role": {"type": "string", "enum": ["customer", "supplier", "both"]},
        "email": {"type": "string"},
        "phone": {"type": "string"},
        "gst_type": {"type": "string", "enum": ["unregistered", "registered_regular", "consumer"]},
        "gstin": {"type": "string", "description": "Required for registered_regular parties."},
        "default_ledger_id": {"type": "integer"},
        "currency": {"type": "string"},
        "payment_terms_id": {"type": "integer"},
        "address": {"type": "object", "description": "address_line1, city and country are required; address_line2, state, postal_code, email and phone are optional."}
    })
}

fn item_fields() -> Value {
    json!({
        "name": {"type": "string"},
        "item_code": {"type": "string"},
        "group_id": {"type": "integer"},
        "usage": {"type": "string", "enum": ["purchases", "sales", "both"]},
        "item_type": {"type": "string", "enum": ["product", "service"]},
        "unit": {"type": "string", "description": "A unit's name; defaults to Unit."},
        "rate": {"type": "string", "description": "A decimal amount in the company currency."},
        "hsn_code": {"type": "string"},
        "tax_id": {"type": "integer"},
        "income_ledger_id": {"type": "integer"},
        "expense_ledger_id": {"type": "integer"},
        "conversions": {"type": "array", "items": {"type": "object"}}
    })
}

/// Every master tool, in the order they are listed.
pub fn tools() -> &'static [MasterTool] {
    use Method as M;
    static TOOLS: std::sync::OnceLock<Vec<MasterTool>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| {
        vec![
            MasterTool {
                name: "get_chart_of_accounts",
                title: "Chart of accounts",
                description: "The account groups and ledgers with their root type and account type.",
                method: M::GET,
                path: "/accounts",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_parties",
                title: "List parties",
                description: "Customers and suppliers. role=customer includes parties with both roles; q searches name, email, phone and GSTIN.",
                method: M::GET,
                path: "/parties",
                write: false,
                schema: || paged(json!({
                    "role": {"type": "string", "enum": ["customer", "supplier", "both"]},
                    "q": {"type": "string"}
                })),
            },
            MasterTool {
                name: "get_party",
                title: "Get a party",
                description: "One customer or supplier with its address, account, GST details and payment terms.",
                method: M::GET,
                path: "/parties/{id}",
                write: false,
                schema: || json!({"type": "object", "properties": {"party_id": {"type": "integer"}}, "required": ["party_id"], "additionalProperties": false}),
            },
            MasterTool {
                name: "create_party",
                title: "Add a party",
                description: "Adds a customer or supplier. Its account and currency default to the company's.",
                method: M::POST,
                path: "/parties",
                write: true,
                schema: || record(&["name", "role"], party_fields()),
            },
            MasterTool {
                name: "update_party",
                title: "Change a party",
                description: "Replaces a party's fields. Send every field to keep, and the revision from get_party.",
                method: M::POST,
                path: "/parties/{id}",
                write: true,
                schema: || {
                    let mut fields = party_fields();
                    fields["party_id"] = json!({"type": "integer"});
                    fields["revision"] = json!({"type": "integer"});
                    record(&["party_id", "name", "role", "revision"], fields)
                },
            },
            MasterTool {
                name: "list_items",
                title: "List items",
                description: "Goods and services with their unit, rate, HSN/SAC code, tax and accounts.",
                method: M::GET,
                path: "/items",
                write: false,
                schema: || paged(json!({
                    "q": {"type": "string"},
                    "group_id": {"type": "integer"}
                })),
            },
            MasterTool {
                name: "create_item",
                title: "Add an item",
                description: "Adds an item. Its sales and purchase accounts default to the company's.",
                method: M::POST,
                path: "/items",
                write: true,
                schema: || record(&["name"], item_fields()),
            },
            MasterTool {
                name: "update_item",
                title: "Change an item",
                description: "Replaces an item's fields. Send every field to keep, and the revision from list_items.",
                method: M::POST,
                path: "/items/{id}",
                write: true,
                schema: || {
                    let mut fields = item_fields();
                    fields["item_id"] = json!({"type": "integer"});
                    fields["revision"] = json!({"type": "integer"});
                    record(&["item_id", "name", "revision"], fields)
                },
            },
            MasterTool {
                name: "list_item_groups",
                title: "List item groups",
                description: "Item groups with their HSN code and tax.",
                method: M::GET,
                path: "/item-groups",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_units",
                title: "List units",
                description: "Units of measure; quantities in a whole unit must be whole numbers.",
                method: M::GET,
                path: "/units",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_taxes",
                title: "List taxes",
                description: "Tax templates and their rows, e.g. GST-18 as CGST 9% + SGST 9%.",
                method: M::GET,
                path: "/taxes",
                write: false,
                schema: || paged(json!({})),
            },
            MasterTool {
                name: "create_tax",
                title: "Add a tax",
                description: "Adds a tax template: rows of ledger_id and rate (percent as text), with an optional payment_ledger_id.",
                method: M::POST,
                path: "/taxes",
                write: true,
                schema: || record(&["name", "details"], json!({
                    "name": {"type": "string"},
                    "details": {"type": "array", "minItems": 1, "items": {"type": "object"}}
                })),
            },
            MasterTool {
                name: "list_payment_terms",
                title: "List payment terms",
                description: "Payment terms templates and their instalments.",
                method: M::GET,
                path: "/payment-terms",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "create_payment_terms",
                title: "Add payment terms",
                description: "Adds payment terms: instalments with invoice_portion (percent), due_basis (days_after_invoice, days_after_month_end or months_after_month_end), credit_days and credit_months. Portions must add up to 100.",
                method: M::POST,
                path: "/payment-terms",
                write: true,
                schema: || record(&["name", "terms"], json!({
                    "name": {"type": "string"},
                    "terms": {"type": "array", "minItems": 1, "items": {"type": "object"}}
                })),
            },
            MasterTool {
                name: "payment_schedule",
                title: "Payment schedule",
                description: "When an invoice of an amount on a date falls due under payment terms.",
                method: M::GET,
                path: "/payment-terms/{id}/schedule",
                write: false,
                schema: || json!({"type": "object", "properties": {
                    "terms_id": {"type": "integer"},
                    "date": {"type": "string", "description": "YYYY-MM-DD"},
                    "amount": {"type": "string"}
                }, "required": ["terms_id", "date", "amount"], "additionalProperties": false}),
            },
            MasterTool {
                name: "list_cost_centres",
                title: "List cost centres",
                description: "The cost centre tree; parent_id links each centre to its group.",
                method: M::GET,
                path: "/cost-centres",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "create_cost_centre",
                title: "Add a cost centre",
                description: "Adds a cost centre or group under a group (parent_id).",
                method: M::POST,
                path: "/cost-centres",
                write: true,
                schema: || record(&["name", "parent_id"], json!({
                    "name": {"type": "string"},
                    "parent_id": {"type": "integer"},
                    "is_group": {"type": "boolean"}
                })),
            },
            MasterTool {
                name: "list_number_series",
                title: "List number series",
                description: "Number series and the next name each will give.",
                method: M::GET,
                path: "/series",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_payment_methods",
                title: "List payment methods",
                description: "Payment methods (cash, bank, transfer) and their ledgers.",
                method: M::GET,
                path: "/payment-methods",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_exchange_rates",
                title: "List exchange rates",
                description: "Recorded exchange rates, newest first.",
                method: M::GET,
                path: "/exchange-rates",
                write: false,
                schema: || paged(json!({
                    "from": {"type": "string"},
                    "to": {"type": "string"}
                })),
            },
            MasterTool {
                name: "get_exchange_rate",
                title: "Exchange rate on a date",
                description: "The rate to use on a date: the latest on or before it, or the inverse of the opposite pair.",
                method: M::GET,
                path: "/exchange-rates/lookup",
                write: false,
                schema: || json!({"type": "object", "properties": {
                    "from": {"type": "string"}, "to": {"type": "string"},
                    "date": {"type": "string", "description": "YYYY-MM-DD"}
                }, "required": ["from", "to", "date"], "additionalProperties": false}),
            },
            MasterTool {
                name: "set_exchange_rate",
                title: "Record an exchange rate",
                description: "Records that one from_currency is rate to_currency on date, replacing that day's rate.",
                method: M::POST,
                path: "/exchange-rates",
                write: true,
                schema: || json!({"type": "object", "properties": {
                    "from_currency": {"type": "string"}, "to_currency": {"type": "string"},
                    "date": {"type": "string"}, "rate": {"type": "string"}
                }, "required": ["from_currency", "to_currency", "date", "rate"], "additionalProperties": false}),
            },
            MasterTool {
                name: "list_fiscal_years",
                title: "List fiscal years",
                description: "The company's fiscal years.",
                method: M::GET,
                path: "/fiscal-years",
                write: false,
                schema: no_args,
            },
            MasterTool {
                name: "list_accounting_periods",
                title: "List accounting periods",
                description: "Accounting periods; postings dated in a closed period are refused.",
                method: M::GET,
                path: "/accounting-periods",
                write: false,
                schema: no_args,
            },
        ]
    })
}

pub fn find(name: &str) -> Option<&'static MasterTool> {
    tools().iter().find(|tool| tool.name == name)
}

/// The MCP tool description, in the catalogue's shape.
pub fn tool_value(tool: &MasterTool) -> Value {
    let mut annotations = json!({
        "title": tool.title,
        "readOnlyHint": !tool.write,
        "destructiveHint": false,
        "openWorldHint": false
    });
    if tool.write {
        annotations["idempotentHint"] =
            json!(tool.name.starts_with("update_") || tool.name == "set_exchange_rate");
    }
    json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": (tool.schema)(),
        "annotations": annotations
    })
}

/// Runs a master tool. The caller has already been checked against its route.
pub async fn run(
    db: &Database,
    name: &str,
    mut args: Map<String, Value>,
) -> Result<Value, ToolFailure> {
    let offset = take(&mut args, "offset").as_u64().unwrap_or(0) as usize;
    let limit = take(&mut args, "limit").as_u64().unwrap_or(25) as usize;
    let list = |value: Value| window(json!({"rows": value}), &["rows"], offset, limit);
    Ok(match name {
        "get_chart_of_accounts" => to_value(db.read(|s| s.chart_of_accounts()).await?),
        "list_parties" => {
            let filter = decode(Value::Object(args))?;
            list(to_value(db.read(move |s| s.parties(&filter)).await?))
        }
        "get_party" => {
            let id = id_of(&mut args, "party_id")?;
            to_value(db.read(move |s| s.party(id)).await?)
        }
        "create_party" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.add_party(input)).await?)
        }
        "update_party" => {
            let id = id_of(&mut args, "party_id")?;
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.update_party(id, input)).await?)
        }
        "list_items" => {
            let filter = decode(Value::Object(args))?;
            list(to_value(db.read(move |s| s.items(&filter)).await?))
        }
        "create_item" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.add_item(input)).await?)
        }
        "update_item" => {
            let id = id_of(&mut args, "item_id")?;
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.update_item(id, input)).await?)
        }
        "list_item_groups" => to_value(db.read(|s| s.item_groups()).await?),
        "list_units" => to_value(db.read(|s| s.units()).await?),
        "list_taxes" => list(to_value(db.read(|s| s.taxes()).await?)),
        "create_tax" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.add_tax(input)).await?)
        }
        "list_payment_terms" => to_value(db.read(|s| s.payment_terms()).await?),
        "create_payment_terms" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.add_payment_terms(input)).await?)
        }
        "payment_schedule" => {
            let id = id_of(&mut args, "terms_id")?;
            let query = decode(Value::Object(args))?;
            to_value(db.read(move |s| s.payment_schedule(id, &query)).await?)
        }
        "list_cost_centres" => to_value(db.read(|s| s.cost_centres()).await?),
        "create_cost_centre" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.add_cost_centre(input)).await?)
        }
        "list_number_series" => to_value(db.read(|s| s.number_series()).await?),
        "list_payment_methods" => to_value(db.read(|s| s.payment_methods()).await?),
        "list_exchange_rates" => {
            let filter = decode(Value::Object(args))?;
            list(to_value(db.read(move |s| s.exchange_rates(&filter)).await?))
        }
        "get_exchange_rate" => {
            let query: ot_store::exchange_rates::RateQuery = decode(Value::Object(args))?;
            match db.read(move |s| s.exchange_rate_on(&query)).await? {
                Some(found) => to_value(found),
                None => {
                    return Err(ToolFailure::Store(ot_store::StoreError::Missing(
                        "No rate is recorded for that pair on or before that date.".into(),
                    )));
                }
            }
        }
        "set_exchange_rate" => {
            let input = decode(Value::Object(args))?;
            to_value(db.write(move |s| s.set_exchange_rate(input)).await?)
        }
        "list_fiscal_years" => to_value(db.read(|s| s.fiscal_years()).await?),
        "list_accounting_periods" => to_value(db.read(|s| s.accounting_periods()).await?),
        _ => return Err(ToolFailure::Invalid(format!("Unknown tool {name}."))),
    })
}
