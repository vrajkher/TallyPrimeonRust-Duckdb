//! The API's machine-readable description at `/api/v1/openapi.json`, and Frappe-style
//! `/api/v1/resource/{doctype}` reads of the masters.
//!
//! The OpenAPI document lists every `/api/v1` route with its method, a summary and
//! the Frappe DocType whose permission it needs. A test reads `main.rs` so a route
//! cannot be added without its entry here.

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use ot_core::auth::Perm;
use serde_json::{Map, Value, json};

use crate::{ApiError, Database, auth::Identity};
use ot_store::StoreError;

/// One `/api/v1` operation: method, path, tag and summary.
pub struct Operation {
    pub method: &'static str,
    pub path: &'static str,
    pub tag: &'static str,
    pub summary: &'static str,
}

const fn op(
    method: &'static str,
    path: &'static str,
    tag: &'static str,
    summary: &'static str,
) -> Operation {
    Operation {
        method,
        path,
        tag,
        summary,
    }
}

/// Every operation of the book API.
pub const OPERATIONS: &[Operation] = &[
    op("get", "/ledgers", "Accounts", "List ledgers"),
    op("post", "/ledgers", "Accounts", "Add a ledger"),
    op(
        "post",
        "/ledgers/{id}/openings",
        "Accounts",
        "Record an opening balance",
    ),
    op("get", "/groups", "Accounts", "List account groups"),
    op("post", "/groups", "Accounts", "Add an account group"),
    op("get", "/accounts", "Accounts", "Chart of accounts"),
    op("get", "/accounts/charts", "Accounts", "Chart templates"),
    op(
        "post",
        "/accounts/chart",
        "Accounts",
        "Apply a chart template",
    ),
    op(
        "post",
        "/groups/{id}/root-type",
        "Accounts",
        "Set a group's root type",
    ),
    op(
        "post",
        "/ledgers/{id}/account",
        "Accounts",
        "Set a ledger's account type",
    ),
    op("get", "/vouchers", "Vouchers", "Day Book"),
    op("post", "/vouchers", "Vouchers", "Post a voucher"),
    op("get", "/vouchers/{id}", "Vouchers", "Get a voucher"),
    op(
        "get",
        "/vouchers/{id}/changes",
        "Vouchers",
        "A voucher's revisions",
    ),
    op(
        "post",
        "/vouchers/{id}/changes",
        "Vouchers",
        "Edit or cancel a voucher",
    ),
    op(
        "get",
        "/vouchers/{id}/changes/{rev}",
        "Vouchers",
        "One revision",
    ),
    op(
        "post",
        "/import",
        "Import",
        "Preview or commit a Tally XML or JSON import",
    ),
    op("get", "/settings", "Settings", "Company settings"),
    op("post", "/settings", "Settings", "Name the company"),
    op(
        "post",
        "/settings/close-period",
        "Settings",
        "Close the books through a date",
    ),
    op(
        "get",
        "/settings/accounting",
        "Settings",
        "Accounting settings",
    ),
    op(
        "post",
        "/settings/accounting",
        "Settings",
        "Change accounting settings",
    ),
    op("get", "/reports/trial-balance", "Reports", "Trial Balance"),
    op(
        "get",
        "/reports/ledgers/{id}",
        "Reports",
        "Ledger statement",
    ),
    op(
        "get",
        "/reports/cost-centres",
        "Reports",
        "Cost centre totals",
    ),
    op(
        "get",
        "/reports/cost-centres/postings",
        "Reports",
        "Cost centre postings",
    ),
    op("get", "/bank/{id}", "Bank", "Bank reconciliation"),
    op("post", "/bank/{id}", "Bank", "Import a bank statement"),
    op("post", "/bank/{id}/matches", "Bank", "Match statement rows"),
    op("post", "/bank/matches/{id}/undo", "Bank", "Undo a match"),
    op("get", "/series", "Number series", "List number series"),
    op("post", "/series", "Number series", "Add a number series"),
    op("get", "/series/types", "Number series", "Document types"),
    op(
        "post",
        "/series/{prefix}",
        "Number series",
        "Change a number series",
    ),
    op(
        "delete",
        "/series/{prefix}",
        "Number series",
        "Delete a number series",
    ),
    op("get", "/parties", "Parties", "List parties"),
    op("post", "/parties", "Parties", "Add a party"),
    op("get", "/parties/{id}", "Parties", "Get a party"),
    op("post", "/parties/{id}", "Parties", "Change a party"),
    op("delete", "/parties/{id}", "Parties", "Delete a party"),
    op("get", "/regional/indian-states", "Parties", "Indian states"),
    op("get", "/units", "Items", "List units"),
    op("post", "/units", "Items", "Add a unit"),
    op("delete", "/units/{name}", "Items", "Delete a unit"),
    op("get", "/item-groups", "Items", "List item groups"),
    op("post", "/item-groups", "Items", "Add an item group"),
    op("post", "/item-groups/{id}", "Items", "Change an item group"),
    op(
        "delete",
        "/item-groups/{id}",
        "Items",
        "Delete an item group",
    ),
    op("get", "/items", "Items", "List items"),
    op("post", "/items", "Items", "Add an item"),
    op("get", "/items/{id}", "Items", "Get an item"),
    op("post", "/items/{id}", "Items", "Change an item"),
    op("delete", "/items/{id}", "Items", "Delete an item"),
    op("get", "/taxes", "Taxes", "List taxes"),
    op("post", "/taxes", "Taxes", "Add a tax"),
    op("post", "/taxes/gst", "Taxes", "Add India's GST taxes"),
    op("get", "/taxes/{id}", "Taxes", "Get a tax"),
    op("post", "/taxes/{id}", "Taxes", "Change a tax"),
    op("delete", "/taxes/{id}", "Taxes", "Delete a tax"),
    op(
        "get",
        "/payment-methods",
        "Payments",
        "List payment methods",
    ),
    op(
        "post",
        "/payment-methods",
        "Payments",
        "Add a payment method",
    ),
    op(
        "post",
        "/payment-methods/{id}",
        "Payments",
        "Change a payment method",
    ),
    op(
        "delete",
        "/payment-methods/{id}",
        "Payments",
        "Delete a payment method",
    ),
    op("get", "/currencies", "Payments", "Common currencies"),
    op("get", "/exchange-rates", "Payments", "List exchange rates"),
    op(
        "post",
        "/exchange-rates",
        "Payments",
        "Record an exchange rate",
    ),
    op(
        "delete",
        "/exchange-rates",
        "Payments",
        "Delete an exchange rate",
    ),
    op(
        "get",
        "/exchange-rates/lookup",
        "Payments",
        "The rate on a date",
    ),
    op("get", "/payment-terms", "Payments", "List payment terms"),
    op("post", "/payment-terms", "Payments", "Add payment terms"),
    op(
        "post",
        "/payment-terms/{id}",
        "Payments",
        "Change payment terms",
    ),
    op(
        "delete",
        "/payment-terms/{id}",
        "Payments",
        "Delete payment terms",
    ),
    op(
        "get",
        "/payment-terms/{id}/schedule",
        "Payments",
        "Due dates for an amount",
    ),
    op("get", "/fiscal-years", "Periods", "List fiscal years"),
    op("post", "/fiscal-years", "Periods", "Add a fiscal year"),
    op(
        "post",
        "/fiscal-years/next",
        "Periods",
        "Add the next fiscal year",
    ),
    op(
        "delete",
        "/fiscal-years/{id}",
        "Periods",
        "Delete a fiscal year",
    ),
    op(
        "post",
        "/fiscal-years/{id}/periods",
        "Periods",
        "Add monthly periods",
    ),
    op(
        "get",
        "/accounting-periods",
        "Periods",
        "List accounting periods",
    ),
    op(
        "post",
        "/accounting-periods",
        "Periods",
        "Add an accounting period",
    ),
    op(
        "delete",
        "/accounting-periods/{id}",
        "Periods",
        "Delete an accounting period",
    ),
    op(
        "post",
        "/accounting-periods/{id}/close",
        "Periods",
        "Close a period",
    ),
    op(
        "post",
        "/accounting-periods/{id}/reopen",
        "Periods",
        "Reopen a period",
    ),
    op("get", "/cost-centres", "Cost centres", "List cost centres"),
    op("post", "/cost-centres", "Cost centres", "Add a cost centre"),
    op(
        "post",
        "/cost-centres/{id}",
        "Cost centres",
        "Change a cost centre",
    ),
    op(
        "delete",
        "/cost-centres/{id}",
        "Cost centres",
        "Delete a cost centre",
    ),
    op(
        "get",
        "/accounting-dimensions",
        "Cost centres",
        "List accounting dimensions",
    ),
    op(
        "post",
        "/accounting-dimensions",
        "Cost centres",
        "Add a dimension",
    ),
    op(
        "delete",
        "/accounting-dimensions/{id}",
        "Cost centres",
        "Delete a dimension",
    ),
    op(
        "post",
        "/accounting-dimensions/{id}/values",
        "Cost centres",
        "Add a dimension value",
    ),
    op(
        "delete",
        "/dimension-values/{id}",
        "Cost centres",
        "Delete a dimension value",
    ),
    op("get", "/company/countries", "Company", "Countries"),
    op(
        "get",
        "/company/defaults",
        "Company",
        "A country's suggestions",
    ),
    op("post", "/company/setup", "Company", "Set up the company"),
    op("post", "/session/password", "Users", "Change your password"),
    op("get", "/users", "Users", "List users"),
    op("post", "/users", "Users", "Add a user"),
    op("post", "/users/{id}", "Users", "Change a user"),
    op("get", "/tokens", "Users", "List API tokens"),
    op("post", "/tokens", "Users", "Create an API token"),
    op("delete", "/tokens/{id}", "Users", "Revoke an API token"),
    op(
        "get",
        "/resource/{doctype}",
        "Resources",
        "Frappe-style list of a master",
    ),
    op(
        "get",
        "/resource/{doctype}/{name}",
        "Resources",
        "Frappe-style read of one record",
    ),
    op("get", "/openapi.json", "Resources", "This description"),
    op("get", "/payments", "Payments", "List payments"),
    op("post", "/payments", "Payments", "Save a draft payment"),
    op(
        "post",
        "/payments/preview",
        "Payments",
        "Preview a payment without saving it",
    ),
    op("get", "/payments/{id}", "Payments", "Get a payment"),
    op(
        "post",
        "/payments/{id}",
        "Payments",
        "Change a draft payment",
    ),
    op(
        "delete",
        "/payments/{id}",
        "Payments",
        "Delete a draft payment",
    ),
    op(
        "post",
        "/payments/{id}/submit",
        "Payments",
        "Submit a payment, post it and settle its invoices",
    ),
    op(
        "post",
        "/payments/{id}/cancel",
        "Payments",
        "Cancel a submitted payment",
    ),
    op("get", "/sales-invoices", "Sales", "List sales invoices"),
    op(
        "post",
        "/sales-invoices",
        "Sales",
        "Save a draft sales invoice",
    ),
    op(
        "post",
        "/sales-invoices/preview",
        "Sales",
        "Preview a sales invoice without saving it",
    ),
    op(
        "get",
        "/sales-invoices/{id}",
        "Sales",
        "Get a sales invoice",
    ),
    op(
        "post",
        "/sales-invoices/{id}",
        "Sales",
        "Change a draft sales invoice",
    ),
    op(
        "delete",
        "/sales-invoices/{id}",
        "Sales",
        "Delete a draft sales invoice",
    ),
    op(
        "post",
        "/sales-invoices/{id}/submit",
        "Sales",
        "Submit a sales invoice and post it",
    ),
    op(
        "post",
        "/sales-invoices/{id}/cancel",
        "Sales",
        "Cancel a submitted sales invoice",
    ),
    op(
        "post",
        "/sales-invoices/{id}/return",
        "Sales",
        "Save a draft credit note of what is not yet returned",
    ),
    op(
        "get",
        "/purchase-invoices",
        "Purchases",
        "List purchase invoices",
    ),
    op(
        "post",
        "/purchase-invoices",
        "Purchases",
        "Save a draft purchase invoice",
    ),
    op(
        "post",
        "/purchase-invoices/preview",
        "Purchases",
        "Preview a purchase invoice without saving it",
    ),
    op(
        "get",
        "/purchase-invoices/{id}",
        "Purchases",
        "Get a purchase invoice",
    ),
    op(
        "post",
        "/purchase-invoices/{id}",
        "Purchases",
        "Change a draft purchase invoice",
    ),
    op(
        "delete",
        "/purchase-invoices/{id}",
        "Purchases",
        "Delete a draft purchase invoice",
    ),
    op(
        "post",
        "/purchase-invoices/{id}/submit",
        "Purchases",
        "Submit a purchase invoice and post it",
    ),
    op(
        "post",
        "/purchase-invoices/{id}/cancel",
        "Purchases",
        "Cancel a submitted purchase invoice",
    ),
    op(
        "post",
        "/purchase-invoices/{id}/return",
        "Purchases",
        "Save a draft debit note of what is not yet returned",
    ),
];

/// The OpenAPI 3.1 document for `/api/v1`.
pub fn document() -> Value {
    let mut paths = Map::new();
    for operation in OPERATIONS {
        let parameters: Vec<Value> = operation
            .path
            .split('/')
            .filter_map(|part| part.strip_prefix('{').and_then(|p| p.strip_suffix('}')))
            .map(|name| json!({"name": name, "in": "path", "required": true, "schema": {"type": "string"}}))
            .collect();
        let mut entry = json!({
            "tags": [operation.tag],
            "summary": operation.summary,
            "operationId": format!(
                "{}_{}",
                operation.method,
                operation.path.trim_start_matches('/').replace(['/', '-', '{', '}', '.'], "_")
            ),
            "responses": {
                "200": {"description": "OK", "content": {"application/json": {}}},
                "400": {"$ref": "#/components/responses/Error"},
                "401": {"$ref": "#/components/responses/Error"},
                "403": {"$ref": "#/components/responses/Error"}
            }
        });
        if !parameters.is_empty() {
            entry["parameters"] = Value::Array(parameters);
        }
        if operation.method == "post" {
            entry["requestBody"] = json!({"content": {"application/json": {}}});
        }
        paths
            .entry(operation.path.to_owned())
            .or_insert_with(|| json!({}))[operation.method] = entry;
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "OpenTally API",
            "version": env!("CARGO_PKG_VERSION"),
            "license": {"name": "AGPL-3.0-only", "identifier": "AGPL-3.0-only"}
        },
        "servers": [{"url": "/api/v1"}],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "session": {"type": "apiKey", "in": "cookie", "name": "ot_session"},
                "token": {"type": "http", "scheme": "bearer"}
            },
            "responses": {
                "Error": {
                    "description": "The request was refused; `error` says why.",
                    "content": {"application/json": {"schema": {
                        "type": "object",
                        "properties": {"error": {"type": "string"}},
                        "required": ["error"]
                    }}}
                }
            }
        },
        "security": [{"session": []}, {"token": []}]
    })
}

pub async fn openapi() -> Json<Value> {
    Json(document())
}

/// The masters readable through `/api/v1/resource/{doctype}`, by Frappe DocType name.
pub const RESOURCES: &[&str] = &[
    "Books Party",
    "Books Item",
    "Books Item Group",
    "Books Uom",
    "Books Tax",
    "Books Payment Method",
    "Books Number Series",
    "Books Account",
];

/// The DocType a resource path names, accepting "Books Party", "books-party" or
/// "party".
pub fn resource_doctype(name: &str) -> Option<&'static str> {
    let wanted = name.trim().to_lowercase().replace(['-', '_'], " ");
    RESOURCES.iter().copied().find(|doctype| {
        let lower = doctype.to_lowercase();
        lower == wanted || lower.strip_prefix("books ") == Some(wanted.as_str())
    })
}

fn missing(doctype: &str) -> ApiError {
    ApiError(StoreError::Missing(format!(
        "{doctype} is not a resource. Use one of: {}.",
        RESOURCES.join(", ")
    )))
}

#[derive(serde::Deserialize)]
pub struct ResourceQuery {
    /// Frappe's paging: rows to skip and rows to return.
    #[serde(default)]
    limit_start: Option<usize>,
    #[serde(default)]
    limit_page_length: Option<usize>,
}

fn rows(value: impl serde::Serialize) -> Vec<Value> {
    match serde_json::to_value(value) {
        Ok(Value::Array(rows)) => rows,
        Ok(Value::Object(object)) => object
            .get("ledgers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// All records of a resource, as JSON rows.
async fn resource_rows(db: &Database, doctype: &'static str) -> Result<Vec<Value>, ApiError> {
    let result = match doctype {
        "Books Party" => db.read(|s| s.parties(&Default::default())).await.map(rows),
        "Books Item" => db.read(|s| s.items(&Default::default())).await.map(rows),
        "Books Item Group" => db.read(|s| s.item_groups()).await.map(rows),
        "Books Uom" => db.read(|s| s.units()).await.map(rows),
        "Books Tax" => db.read(|s| s.taxes()).await.map(rows),
        "Books Payment Method" => db.read(|s| s.payment_methods()).await.map(rows),
        "Books Number Series" => db.read(|s| s.number_series()).await.map(rows),
        "Books Account" => db.read(|s| s.chart_of_accounts()).await.map(rows),
        _ => return Err(missing(doctype)),
    };
    result.map_err(ApiError)
}

/// `GET /api/v1/resource/{doctype}`: `{"data": [...]}`, as Frappe's REST API answers.
pub async fn list_resource(
    state: State<Database>,
    identity: Extension<Identity>,
    path: Path<String>,
    query: Query<ResourceQuery>,
) -> Response {
    match list_resource_inner(state, identity, path, query).await {
        Ok(json) => json.into_response(),
        Err(response) => *response,
    }
}

async fn list_resource_inner(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Path(doctype): Path<String>,
    Query(query): Query<ResourceQuery>,
) -> Result<Json<Value>, Box<Response>> {
    let doctype =
        resource_doctype(&doctype).ok_or_else(|| Box::new(missing(&doctype).into_response()))?;
    identity
        .require(doctype, Perm::Read)
        .map_err(|e| Box::new(e.into_response()))?;
    let all = resource_rows(&db, doctype)
        .await
        .map_err(|e| Box::new(e.into_response()))?;
    let start = query.limit_start.unwrap_or(0);
    let length = query.limit_page_length.unwrap_or(20).min(500);
    let data: Vec<Value> = all.into_iter().skip(start).take(length).collect();
    Ok(Json(json!({"data": data})))
}

/// `GET /api/v1/resource/{doctype}/{name}`: one record by its name (or prefix, for
/// number series; or id).
pub async fn get_resource(
    state: State<Database>,
    identity: Extension<Identity>,
    path: Path<(String, String)>,
) -> Response {
    match get_resource_inner(state, identity, path).await {
        Ok(json) => json.into_response(),
        Err(response) => *response,
    }
}

async fn get_resource_inner(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Path((doctype, name)): Path<(String, String)>,
) -> Result<Json<Value>, Box<Response>> {
    let doctype =
        resource_doctype(&doctype).ok_or_else(|| Box::new(missing(&doctype).into_response()))?;
    identity
        .require(doctype, Perm::Read)
        .map_err(|e| Box::new(e.into_response()))?;
    let wanted = name.trim().to_lowercase();
    let found = resource_rows(&db, doctype)
        .await
        .map_err(|e| Box::new(e.into_response()))?
        .into_iter()
        .find(|row| {
            ["name", "prefix"]
                .iter()
                .filter_map(|key| row.get(*key).and_then(Value::as_str))
                .any(|value| value.to_lowercase() == wanted)
                || row
                    .get("id")
                    .and_then(Value::as_i64)
                    .map(|id| id.to_string())
                    == Some(wanted.clone())
        });
    found.map(|row| Json(json!({"data": row}))).ok_or_else(|| {
        Box::new(
            ApiError(StoreError::Missing(format!("{doctype} {name} not found."))).into_response(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `.route("...", get(..).post(..))` calls of `book_routes` in main.rs.
    fn declared_routes() -> Vec<(String, String)> {
        let source = include_str!("main.rs");
        let start = source.find("fn book_routes()").expect("book_routes exists");
        let end = start + source[start..].find("\n}\n").expect("book_routes ends");
        let body = &source[start..end];
        let mut routes = Vec::new();
        for chunk in body.split(".route(").skip(1) {
            let path = chunk.split('"').nth(1).expect("a route path").to_owned();
            let handlers = chunk.split_once(',').map_or("", |(_, rest)| rest);
            let handlers = handlers.split(".route(").next().unwrap_or("");
            for method in ["get", "post", "delete"] {
                let call = format!("{method}(");
                let dotted = format!(".{method}(");
                let starts = handlers.trim_start().starts_with(&call)
                    || handlers
                        .trim_start()
                        .starts_with(&format!("axum::routing::{call}"));
                if starts || handlers.contains(&dotted) {
                    routes.push((method.to_owned(), path.clone()));
                }
            }
        }
        // invoice_routes adds the same routes under each invoice prefix.
        for prefix in ["/sales-invoices", "/purchase-invoices"] {
            for (method, suffix) in [
                ("get", ""),
                ("post", ""),
                ("post", "/preview"),
                ("get", "/{id}"),
                ("post", "/{id}"),
                ("delete", "/{id}"),
                ("post", "/{id}/return"),
                ("post", "/{id}/submit"),
                ("post", "/{id}/cancel"),
            ] {
                routes.push((method.to_owned(), format!("{prefix}{suffix}")));
            }
        }
        routes
    }

    #[test]
    fn every_route_is_described() {
        let routes = declared_routes();
        assert!(routes.len() > 80, "found {} routes", routes.len());
        for (method, path) in &routes {
            assert!(
                OPERATIONS
                    .iter()
                    .any(|op| op.method == method && op.path == path),
                "{method} {path} is not in the OpenAPI document"
            );
        }
        for op in OPERATIONS {
            assert!(
                routes.iter().any(|(m, p)| m == op.method && p == op.path),
                "{} {} is described but not routed",
                op.method,
                op.path
            );
        }
    }

    #[test]
    fn the_document_is_openapi() {
        let doc = document();
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(
            doc["paths"]["/parties/{id}"]["get"]["parameters"][0]["name"],
            "id"
        );
        assert!(doc["paths"]["/parties"]["post"]["requestBody"].is_object());
    }

    #[test]
    fn resources_accept_frappe_and_short_names() {
        assert_eq!(resource_doctype("Books Party"), Some("Books Party"));
        assert_eq!(
            resource_doctype("books-item-group"),
            Some("Books Item Group")
        );
        assert_eq!(resource_doctype("party"), Some("Books Party"));
        assert_eq!(resource_doctype("Sales Invoice"), None);
    }
}
