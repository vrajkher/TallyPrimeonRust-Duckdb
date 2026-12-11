#[cfg(test)]
mod api_tests;
mod auth;
mod cli;
mod db;
mod mcp;
mod openapi;

use std::{
    env, fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
};

use axum::{
    Extension, Json, Router,
    extract::{FromRef, Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use ot_core::auth::Perm;
use serde::Serialize;

use ot_store::bank::{
    MatchRequest, MatchResult, Review, StatementImport, StatementImportResult, UndoMatch,
};
use ot_store::imports::{ImportRequest, ImportSummary};
use ot_store::reports::{
    AccountGroup, BookSettings, ClosePeriod, CompanyName, CostFilter, CostTotal, NewGroup, Opening,
    Period, Statement, StatementLine, TrialBalance,
};
use ot_store::{
    Ledger, NewLedger, NewVoucher, Register, RegisterFilter, Store, StoreError, Voucher,
    VoucherChange, VoucherEvent,
};

use auth::{AppState, AuthError, Identity};
use db::Database;

impl FromRef<AppState> for Database {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}
type ApiResult<T> = Result<T, ApiError>;

struct ApiError(StoreError);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorBody {
            error: String,
        }

        let (status, error) = match self.0 {
            StoreError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            StoreError::Conflict(message) => (StatusCode::CONFLICT, message),
            StoreError::Missing(message) => (StatusCode::NOT_FOUND, message),
            StoreError::Database(error) => {
                eprintln!("DuckDB error: {error}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The local database could not complete the request.".to_owned(),
                )
            }
            StoreError::Unavailable => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "The local database is unavailable.".to_owned(),
            ),
        };
        (status, Json(ErrorBody { error })).into_response()
    }
}

async fn list_ledgers(State(db): State<Database>) -> ApiResult<Json<Vec<Ledger>>> {
    db.read(|store| store.ledgers())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_ledger(
    State(db): State<Database>,
    Json(input): Json<NewLedger>,
) -> ApiResult<(StatusCode, Json<Ledger>)> {
    let ledger = db
        .write(|store| store.add_ledger(input))
        .await
        .map_err(ApiError)?;
    Ok((StatusCode::CREATED, Json(ledger)))
}

async fn list_vouchers(
    State(db): State<Database>,
    Query(filter): Query<RegisterFilter>,
) -> ApiResult<Json<Register>> {
    db.read(|store| store.register(filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn get_voucher(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<Json<Voucher>> {
    db.read(move |store| store.voucher(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_voucher(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Json(input): Json<NewVoucher>,
) -> Result<(StatusCode, Json<Voucher>), AuthError> {
    identity.require(auth::voucher_doctype(input.kind_key()), Perm::Submit)?;
    let actor = identity.actor();
    let (voucher, created) = db
        .write(move |store| store.add_voucher_by(input, &actor))
        .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(voucher)))
}

async fn revise_voucher(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<i64>,
    Json(mut input): Json<VoucherChange>,
) -> Result<Json<Voucher>, AuthError> {
    // Editing needs Amend on both the current and the new kind; cancelling needs Cancel.
    let current = db.read(move |store| store.voucher(id)).await?;
    match input.replacement() {
        Some(replacement) => {
            identity.require(auth::voucher_doctype(current.kind()), Perm::Amend)?;
            identity.require(auth::voucher_doctype(replacement.kind_key()), Perm::Amend)?;
        }
        None => identity.require(auth::voucher_doctype(current.kind()), Perm::Cancel)?,
    }
    if identity.user.is_some() {
        input.set_actor(identity.actor());
    }
    Ok(Json(
        db.write(move |store| store.change_voucher(id, input))
            .await?,
    ))
}

async fn history(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Vec<VoucherEvent>>> {
    db.read(move |store| store.history(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn revision(
    State(db): State<Database>,
    Path((id, rev)): Path<(i64, i32)>,
) -> ApiResult<Json<VoucherEvent>> {
    db.read(move |store| store.history_revision(id, rev))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn import_book(
    State(db): State<Database>,
    Json(input): Json<ImportRequest>,
) -> ApiResult<Json<ImportSummary>> {
    db.write(|store| store.import(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn groups(State(db): State<Database>) -> ApiResult<Json<Vec<AccountGroup>>> {
    db.read(|store| store.groups())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_group(
    State(db): State<Database>,
    Json(input): Json<NewGroup>,
) -> ApiResult<Json<AccountGroup>> {
    db.write(|store| store.add_group(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn settings(State(db): State<Database>) -> ApiResult<Json<BookSettings>> {
    db.read(|store| store.settings())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn name_company(
    State(db): State<Database>,
    Json(input): Json<CompanyName>,
) -> ApiResult<Json<BookSettings>> {
    db.write(|store| store.name_company(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn close_period(
    State(db): State<Database>,
    Json(input): Json<ClosePeriod>,
) -> ApiResult<Json<BookSettings>> {
    db.write(|store| store.close_period(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn opening(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<Opening>,
) -> ApiResult<Json<()>> {
    db.write(move |store| store.record_opening(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn trial_balance(
    State(db): State<Database>,
    Query(period): Query<Period>,
) -> ApiResult<Json<TrialBalance>> {
    db.read(|store| store.trial_balance(period))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn statement(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Query(period): Query<Period>,
) -> ApiResult<Json<Statement>> {
    db.read(move |store| store.statement(id, period))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn cost_totals(
    State(db): State<Database>,
    Query(period): Query<Period>,
) -> ApiResult<Json<Vec<CostTotal>>> {
    db.read(|store| store.cost_totals(period))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn cost_postings(
    State(db): State<Database>,
    Query(filter): Query<CostFilter>,
) -> ApiResult<Json<Vec<StatementLine>>> {
    db.read(|store| store.cost_postings(filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn bank_import(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<StatementImport>,
) -> ApiResult<Json<StatementImportResult>> {
    db.write(move |store| store.import_statement(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn bank_review(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Query(period): Query<Period>,
) -> ApiResult<Json<Review>> {
    db.read(move |store| store.reconciliation(id, period))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn bank_match(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<MatchRequest>,
) -> ApiResult<Json<MatchResult>> {
    db.write(move |store| store.reconcile(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn bank_undo(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<UndoMatch>,
) -> ApiResult<Json<()>> {
    db.write(move |store| store.undo_reconciliation(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn chart_of_accounts(
    State(db): State<Database>,
) -> ApiResult<Json<ot_store::chart::ChartOfAccounts>> {
    db.read(|store| store.chart_of_accounts())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn chart_templates() -> Json<Vec<ot_core::accounts::ChartInfo>> {
    Json(ot_core::accounts::charts())
}

#[derive(serde::Deserialize)]
struct ChartChoice {
    chart: String,
}

async fn apply_chart(
    State(db): State<Database>,
    Json(input): Json<ChartChoice>,
) -> ApiResult<Json<ot_store::chart::ChartApplied>> {
    db.write(move |store| store.apply_chart(&input.chart))
        .await
        .map(Json)
        .map_err(ApiError)
}

#[derive(serde::Deserialize)]
struct RootChoice {
    root_type: ot_core::accounts::RootType,
}

async fn set_group_root_type(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<RootChoice>,
) -> ApiResult<Json<ot_store::chart::GroupAccount>> {
    db.write(move |store| store.set_group_root_type(id, input.root_type))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn set_ledger_account(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::chart::LedgerAccountUpdate>,
) -> ApiResult<Json<ot_store::chart::LedgerAccount>> {
    db.write(move |store| store.set_ledger_account(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn accounting_settings(
    State(db): State<Database>,
) -> ApiResult<Json<ot_store::chart::AccountingSettings>> {
    db.read(|store| store.accounting_settings())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn update_accounting_settings(
    State(db): State<Database>,
    Json(input): Json<ot_store::chart::SettingsUpdate>,
) -> ApiResult<Json<ot_store::chart::AccountingSettings>> {
    db.write(move |store| store.update_accounting_settings(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn number_series(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::series::SeriesRow>>> {
    db.read(|store| store.number_series())
        .await
        .map(Json)
        .map_err(ApiError)
}

#[derive(serde::Serialize)]
struct SeriesTypeInfo {
    key: &'static str,
    label: &'static str,
    standard_prefix: &'static str,
}

async fn series_types() -> Json<Vec<SeriesTypeInfo>> {
    Json(
        ot_core::series::SeriesType::ALL
            .into_iter()
            .map(|kind| SeriesTypeInfo {
                key: kind.key(),
                label: kind.label(),
                standard_prefix: kind.standard_prefix(),
            })
            .collect(),
    )
}

async fn add_number_series(
    State(db): State<Database>,
    Json(input): Json<ot_store::series::NewSeries>,
) -> ApiResult<(StatusCode, Json<ot_store::series::SeriesRow>)> {
    db.write(move |store| store.add_number_series(input))
        .await
        .map(|row| (StatusCode::CREATED, Json(row)))
        .map_err(ApiError)
}

async fn update_number_series(
    State(db): State<Database>,
    Path(prefix): Path<String>,
    Json(input): Json<ot_store::series::SeriesUpdate>,
) -> ApiResult<Json<ot_store::series::SeriesRow>> {
    db.write(move |store| store.update_number_series(&prefix, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_number_series(
    State(db): State<Database>,
    Path(prefix): Path<String>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_number_series(&prefix))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn parties(
    State(db): State<Database>,
    Query(filter): Query<ot_store::parties::PartyFilter>,
) -> ApiResult<Json<Vec<ot_store::parties::Party>>> {
    db.read(move |store| store.parties(&filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn party(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ot_store::parties::Party>> {
    db.read(move |store| store.party(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_party(
    State(db): State<Database>,
    Json(input): Json<ot_store::parties::PartyInput>,
) -> ApiResult<(StatusCode, Json<ot_store::parties::Party>)> {
    db.write(move |store| store.add_party(input))
        .await
        .map(|party| (StatusCode::CREATED, Json(party)))
        .map_err(ApiError)
}

async fn update_party(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::parties::PartyInput>,
) -> ApiResult<Json<ot_store::parties::Party>> {
    db.write(move |store| store.update_party(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_party(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_party(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn units(State(db): State<Database>) -> ApiResult<Json<Vec<ot_store::items::Unit>>> {
    db.read(|store| store.units())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_unit(
    State(db): State<Database>,
    Json(input): Json<ot_store::items::NewUnit>,
) -> ApiResult<(StatusCode, Json<ot_store::items::Unit>)> {
    db.write(move |store| store.add_unit(input))
        .await
        .map(|unit| (StatusCode::CREATED, Json(unit)))
        .map_err(ApiError)
}

async fn delete_unit(
    State(db): State<Database>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_unit(&name))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn item_groups(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::items::ItemGroup>>> {
    db.read(|store| store.item_groups())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_item_group(
    State(db): State<Database>,
    Json(input): Json<ot_store::items::ItemGroupInput>,
) -> ApiResult<(StatusCode, Json<ot_store::items::ItemGroup>)> {
    db.write(move |store| store.add_item_group(input))
        .await
        .map(|group| (StatusCode::CREATED, Json(group)))
        .map_err(ApiError)
}

async fn update_item_group(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::items::ItemGroupInput>,
) -> ApiResult<Json<ot_store::items::ItemGroup>> {
    db.write(move |store| store.update_item_group(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_item_group(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_item_group(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn items(
    State(db): State<Database>,
    Query(filter): Query<ot_store::items::ItemFilter>,
) -> ApiResult<Json<Vec<ot_store::items::Item>>> {
    db.read(move |store| store.items(&filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn item(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ot_store::items::Item>> {
    db.read(move |store| store.item(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_item(
    State(db): State<Database>,
    Json(input): Json<ot_store::items::ItemInput>,
) -> ApiResult<(StatusCode, Json<ot_store::items::Item>)> {
    db.write(move |store| store.add_item(input))
        .await
        .map(|item| (StatusCode::CREATED, Json(item)))
        .map_err(ApiError)
}

async fn update_item(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::items::ItemInput>,
) -> ApiResult<Json<ot_store::items::Item>> {
    db.write(move |store| store.update_item(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_item(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_item(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn taxes(State(db): State<Database>) -> ApiResult<Json<Vec<ot_store::taxes::Tax>>> {
    db.read(|store| store.taxes())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn tax(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ot_store::taxes::Tax>> {
    db.read(move |store| store.tax(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_tax(
    State(db): State<Database>,
    Json(input): Json<ot_store::taxes::TaxInput>,
) -> ApiResult<(StatusCode, Json<ot_store::taxes::Tax>)> {
    db.write(move |store| store.add_tax(input))
        .await
        .map(|tax| (StatusCode::CREATED, Json(tax)))
        .map_err(ApiError)
}

async fn update_tax(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::taxes::TaxInput>,
) -> ApiResult<Json<ot_store::taxes::Tax>> {
    db.write(move |store| store.update_tax(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_tax(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_tax(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

/// Adds India's GST ledgers and taxes; existing ones are kept.
async fn add_gst_taxes(State(db): State<Database>) -> ApiResult<Json<Vec<ot_store::taxes::Tax>>> {
    db.write(|store| store.add_gst_taxes())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn payment_methods(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::payment_methods::PaymentMethod>>> {
    db.read(|store| store.payment_methods())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_payment_method(
    State(db): State<Database>,
    Json(input): Json<ot_store::payment_methods::PaymentMethodInput>,
) -> ApiResult<(StatusCode, Json<ot_store::payment_methods::PaymentMethod>)> {
    db.write(move |store| store.add_payment_method(input))
        .await
        .map(|method| (StatusCode::CREATED, Json(method)))
        .map_err(ApiError)
}

async fn update_payment_method(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::payment_methods::PaymentMethodInput>,
) -> ApiResult<Json<ot_store::payment_methods::PaymentMethod>> {
    db.write(move |store| store.update_payment_method(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_payment_method(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_payment_method(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

/// Currency codes offered first in forms; any ISO 4217 code is accepted.
async fn currencies() -> Json<&'static [&'static str]> {
    Json(ot_core::money::COMMON_CURRENCIES)
}

async fn exchange_rates(
    State(db): State<Database>,
    Query(filter): Query<ot_store::exchange_rates::RateFilter>,
) -> ApiResult<Json<Vec<ot_store::exchange_rates::ExchangeRate>>> {
    db.read(move |store| store.exchange_rates(&filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn set_exchange_rate(
    State(db): State<Database>,
    Json(input): Json<ot_store::exchange_rates::ExchangeRate>,
) -> ApiResult<Json<ot_store::exchange_rates::ExchangeRate>> {
    db.write(move |store| store.set_exchange_rate(input))
        .await
        .map(Json)
        .map_err(ApiError)
}

#[derive(serde::Deserialize)]
struct RateKey {
    from: String,
    to: String,
    date: String,
}

async fn delete_exchange_rate(
    State(db): State<Database>,
    Query(key): Query<RateKey>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_exchange_rate(&key.from, &key.to, &key.date))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

/// The rate to use on a date; 404 when none is recorded for the pair.
async fn exchange_rate_lookup(
    State(db): State<Database>,
    Query(query): Query<ot_store::exchange_rates::RateQuery>,
) -> ApiResult<Json<ot_store::exchange_rates::RateFound>> {
    let (from, to, date) = (query.from.clone(), query.to.clone(), query.date.clone());
    db.read(move |store| store.exchange_rate_on(&query))
        .await
        .map_err(ApiError)?
        .map(Json)
        .ok_or_else(|| {
            ApiError(StoreError::Missing(format!(
                "No {} to {} rate is recorded on or before {}.",
                from.trim().to_uppercase(),
                to.trim().to_uppercase(),
                date.trim()
            )))
        })
}

async fn fiscal_years(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::periods::FiscalYear>>> {
    db.read(|store| store.fiscal_years())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_fiscal_year(
    State(db): State<Database>,
    Json(input): Json<ot_store::periods::FiscalYearInput>,
) -> ApiResult<(StatusCode, Json<ot_store::periods::FiscalYear>)> {
    db.write(move |store| store.add_fiscal_year(input))
        .await
        .map(|year| (StatusCode::CREATED, Json(year)))
        .map_err(ApiError)
}

async fn add_next_fiscal_year(
    State(db): State<Database>,
) -> ApiResult<(StatusCode, Json<ot_store::periods::FiscalYear>)> {
    db.write(|store| store.add_next_fiscal_year())
        .await
        .map(|year| (StatusCode::CREATED, Json(year)))
        .map_err(ApiError)
}

async fn delete_fiscal_year(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_fiscal_year(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn add_monthly_periods(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Vec<ot_store::periods::AccountingPeriod>>> {
    db.write(move |store| store.add_monthly_periods(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn accounting_periods(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::periods::AccountingPeriod>>> {
    db.read(|store| store.accounting_periods())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_accounting_period(
    State(db): State<Database>,
    Json(input): Json<ot_store::periods::AccountingPeriodInput>,
) -> ApiResult<(StatusCode, Json<ot_store::periods::AccountingPeriod>)> {
    db.write(move |store| store.add_accounting_period(input))
        .await
        .map(|period| (StatusCode::CREATED, Json(period)))
        .map_err(ApiError)
}

async fn close_accounting_period(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ot_store::periods::AccountingPeriod>> {
    let today = ot_core::setup::today_utc();
    db.write(move |store| store.close_accounting_period(id, today))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn reopen_accounting_period(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ot_store::periods::AccountingPeriod>> {
    db.write(move |store| store.reopen_accounting_period(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_accounting_period(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_accounting_period(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn cost_centres(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::cost_centres::CostCentre>>> {
    db.read(|store| store.cost_centres())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_cost_centre(
    State(db): State<Database>,
    Json(input): Json<ot_store::cost_centres::CostCentreInput>,
) -> ApiResult<(StatusCode, Json<ot_store::cost_centres::CostCentre>)> {
    db.write(move |store| store.add_cost_centre(input))
        .await
        .map(|centre| (StatusCode::CREATED, Json(centre)))
        .map_err(ApiError)
}

async fn update_cost_centre(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::cost_centres::CostCentreInput>,
) -> ApiResult<Json<ot_store::cost_centres::CostCentre>> {
    db.write(move |store| store.update_cost_centre(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_cost_centre(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_cost_centre(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn accounting_dimensions(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::cost_centres::AccountingDimension>>> {
    db.read(|store| store.accounting_dimensions())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_accounting_dimension(
    State(db): State<Database>,
    Json(input): Json<ot_store::cost_centres::NameInput>,
) -> ApiResult<(
    StatusCode,
    Json<ot_store::cost_centres::AccountingDimension>,
)> {
    db.write(move |store| store.add_accounting_dimension(input))
        .await
        .map(|dimension| (StatusCode::CREATED, Json(dimension)))
        .map_err(ApiError)
}

async fn delete_accounting_dimension(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_accounting_dimension(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn add_dimension_value(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::cost_centres::NameInput>,
) -> ApiResult<Json<ot_store::cost_centres::AccountingDimension>> {
    db.write(move |store| store.add_dimension_value(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_dimension_value(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_dimension_value(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn payment_terms(
    State(db): State<Database>,
) -> ApiResult<Json<Vec<ot_store::payment_terms::PaymentTerms>>> {
    db.read(|store| store.payment_terms())
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_payment_terms(
    State(db): State<Database>,
    Json(input): Json<ot_store::payment_terms::PaymentTermsInput>,
) -> ApiResult<(StatusCode, Json<ot_store::payment_terms::PaymentTerms>)> {
    db.write(move |store| store.add_payment_terms(input))
        .await
        .map(|terms| (StatusCode::CREATED, Json(terms)))
        .map_err(ApiError)
}

async fn update_payment_terms(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<ot_store::payment_terms::PaymentTermsInput>,
) -> ApiResult<Json<ot_store::payment_terms::PaymentTerms>> {
    db.write(move |store| store.update_payment_terms(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_payment_terms(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_payment_terms(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn payment_schedule(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Query(query): Query<ot_store::payment_terms::ScheduleQuery>,
) -> ApiResult<Json<Vec<ot_store::payment_terms::ScheduledPayment>>> {
    db.read(move |store| store.payment_schedule(id, &query))
        .await
        .map(Json)
        .map_err(ApiError)
}

/// Indian states and union territories, for address forms.
async fn indian_states() -> Json<Vec<&'static str>> {
    Json(
        ot_core::regional::INDIAN_STATES
            .iter()
            .map(|(_, name)| *name)
            .collect(),
    )
}

async fn company_countries() -> Json<Vec<String>> {
    Json(ot_core::setup::countries())
}

#[derive(serde::Deserialize)]
struct CountryQuery {
    country: String,
}

async fn company_defaults(
    Query(query): Query<CountryQuery>,
) -> ApiResult<Json<ot_core::setup::CountryDefaults>> {
    ot_core::setup::country_defaults(query.country.trim(), ot_core::setup::today_utc())
        .map(Json)
        .map_err(|e| ApiError(StoreError::Invalid(e.to_string())))
}

async fn company_setup(
    State(db): State<Database>,
    Json(input): Json<ot_store::chart::CompanySetup>,
) -> ApiResult<Json<ot_store::chart::SetupResult>> {
    let today = ot_core::setup::today_utc();
    db.write(move |store| store.setup_company(input, today))
        .await
        .map(Json)
        .map_err(ApiError)
}

/// The book's API routes, served at both `/api` and `/api/v1`.
use ot_store::invoices::{
    Invoice, InvoiceAction, InvoiceFilter, InvoiceInput, InvoiceKind, ReturnRequest,
};

async fn list_invoices(
    kind: InvoiceKind,
    db: Database,
    filter: InvoiceFilter,
) -> ApiResult<Json<Vec<Invoice>>> {
    db.read(move |store| store.invoices(kind, &filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn get_invoice(kind: InvoiceKind, db: Database, id: i64) -> ApiResult<Json<Invoice>> {
    db.read(move |store| store.invoice(kind, id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn preview_invoice(
    kind: InvoiceKind,
    db: Database,
    input: InvoiceInput,
) -> ApiResult<Json<Invoice>> {
    db.read(move |store| store.preview_invoice(kind, &input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_invoice(
    kind: InvoiceKind,
    db: Database,
    input: InvoiceInput,
) -> ApiResult<(StatusCode, Json<Invoice>)> {
    db.write(move |store| store.add_invoice(kind, input))
        .await
        .map(|invoice| (StatusCode::CREATED, Json(invoice)))
        .map_err(ApiError)
}

async fn update_invoice(
    kind: InvoiceKind,
    db: Database,
    id: i64,
    input: InvoiceInput,
) -> ApiResult<Json<Invoice>> {
    db.write(move |store| store.update_invoice(kind, id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_invoice(kind: InvoiceKind, db: Database, id: i64) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_invoice(kind, id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn submit_invoice(
    kind: InvoiceKind,
    db: Database,
    identity: Identity,
    id: i64,
    action: InvoiceAction,
) -> ApiResult<Json<Invoice>> {
    let actor = identity.actor();
    db.write(move |store| store.submit_invoice(kind, id, &action, &actor))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn cancel_invoice(
    kind: InvoiceKind,
    db: Database,
    identity: Identity,
    id: i64,
    action: InvoiceAction,
) -> ApiResult<Json<Invoice>> {
    let actor = identity.actor();
    db.write(move |store| store.cancel_invoice(kind, id, &action, &actor))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn draft_return(
    kind: InvoiceKind,
    db: Database,
    id: i64,
    request: ReturnRequest,
) -> ApiResult<(StatusCode, Json<Invoice>)> {
    db.write(move |store| store.draft_return(kind, id, &request))
        .await
        .map(|invoice| (StatusCode::CREATED, Json(invoice)))
        .map_err(ApiError)
}

/// The routes of one kind of invoice, under `/sales-invoices` or `/purchase-invoices`.
fn invoice_routes(router: Router<AppState>, prefix: &str, kind: InvoiceKind) -> Router<AppState> {
    router
        .route(
            prefix,
            get(
                move |State(db): State<Database>, Query(f): Query<InvoiceFilter>| {
                    list_invoices(kind, db, f)
                },
            )
            .post(
                move |State(db): State<Database>, Json(input): Json<InvoiceInput>| {
                    add_invoice(kind, db, input)
                },
            ),
        )
        .route(
            &format!("{prefix}/preview"),
            post(
                move |State(db): State<Database>, Json(input): Json<InvoiceInput>| {
                    preview_invoice(kind, db, input)
                },
            ),
        )
        .route(
            &format!("{prefix}/{{id}}"),
            get(move |State(db): State<Database>, Path(id): Path<i64>| get_invoice(kind, db, id))
                .post(
                    move |State(db): State<Database>,
                          Path(id): Path<i64>,
                          Json(input): Json<InvoiceInput>| {
                        update_invoice(kind, db, id, input)
                    },
                )
                .delete(move |State(db): State<Database>, Path(id): Path<i64>| {
                    delete_invoice(kind, db, id)
                }),
        )
        .route(
            &format!("{prefix}/{{id}}/submit"),
            post(
                move |State(db): State<Database>,
                      Extension(identity): Extension<Identity>,
                      Path(id): Path<i64>,
                      Json(action): Json<InvoiceAction>| {
                    submit_invoice(kind, db, identity, id, action)
                },
            ),
        )
        .route(
            &format!("{prefix}/{{id}}/return"),
            post(
                move |State(db): State<Database>,
                      Path(id): Path<i64>,
                      Json(request): Json<ReturnRequest>| {
                    draft_return(kind, db, id, request)
                },
            ),
        )
        .route(
            &format!("{prefix}/{{id}}/cancel"),
            post(
                move |State(db): State<Database>,
                      Extension(identity): Extension<Identity>,
                      Path(id): Path<i64>,
                      Json(action): Json<InvoiceAction>| {
                    cancel_invoice(kind, db, identity, id, action)
                },
            ),
        )
}

use ot_store::payments::{Payment, PaymentAction, PaymentFilter, PaymentInput};

async fn list_payments(
    State(db): State<Database>,
    Query(filter): Query<PaymentFilter>,
) -> ApiResult<Json<Vec<Payment>>> {
    db.read(move |store| store.payments(&filter))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn get_payment(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<Json<Payment>> {
    db.read(move |store| store.payment(id))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn preview_payment(
    State(db): State<Database>,
    Json(input): Json<PaymentInput>,
) -> ApiResult<Json<Payment>> {
    db.read(move |store| store.preview_payment(&input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn add_payment(
    State(db): State<Database>,
    Json(input): Json<PaymentInput>,
) -> ApiResult<(StatusCode, Json<Payment>)> {
    db.write(move |store| store.add_payment(input))
        .await
        .map(|payment| (StatusCode::CREATED, Json(payment)))
        .map_err(ApiError)
}

async fn update_payment(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Json(input): Json<PaymentInput>,
) -> ApiResult<Json<Payment>> {
    db.write(move |store| store.update_payment(id, input))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn delete_payment(State(db): State<Database>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    db.write(move |store| store.delete_payment(id))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(ApiError)
}

async fn submit_payment(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<i64>,
    Json(action): Json<PaymentAction>,
) -> ApiResult<Json<Payment>> {
    let actor = identity.actor();
    db.write(move |store| store.submit_payment(id, &action, &actor))
        .await
        .map(Json)
        .map_err(ApiError)
}

async fn cancel_payment(
    State(db): State<Database>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<i64>,
    Json(action): Json<PaymentAction>,
) -> ApiResult<Json<Payment>> {
    let actor = identity.actor();
    db.write(move |store| store.cancel_payment(id, &action, &actor))
        .await
        .map(Json)
        .map_err(ApiError)
}

fn book_routes() -> Router<AppState> {
    let router = Router::new()
        .route("/ledgers", get(list_ledgers).post(add_ledger))
        .route("/vouchers", get(list_vouchers).post(add_voucher))
        .route("/vouchers/{id}", get(get_voucher))
        .route("/vouchers/{id}/changes", get(history).post(revise_voucher))
        .route("/vouchers/{id}/changes/{rev}", get(revision))
        .route(
            "/import",
            axum::routing::post(import_book)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/groups", get(groups).post(add_group))
        .route("/settings", get(settings).post(name_company))
        .route("/settings/close-period", axum::routing::post(close_period))
        .route("/ledgers/{id}/openings", axum::routing::post(opening))
        .route("/reports/trial-balance", get(trial_balance))
        .route("/reports/ledgers/{id}", get(statement))
        .route("/reports/cost-centres", get(cost_totals))
        .route("/reports/cost-centres/postings", get(cost_postings))
        .route("/bank/{id}", get(bank_review).post(bank_import))
        .route("/bank/{id}/matches", axum::routing::post(bank_match))
        .route("/bank/matches/{id}/undo", axum::routing::post(bank_undo))
        .route("/accounts", get(chart_of_accounts))
        .route("/accounts/charts", get(chart_templates))
        .route("/accounts/chart", post(apply_chart))
        .route("/groups/{id}/root-type", post(set_group_root_type))
        .route("/ledgers/{id}/account", post(set_ledger_account))
        .route(
            "/settings/accounting",
            get(accounting_settings).post(update_accounting_settings),
        )
        .route("/series", get(number_series).post(add_number_series))
        .route("/series/types", get(series_types))
        .route(
            "/series/{prefix}",
            post(update_number_series).delete(delete_number_series),
        )
        .route("/parties", get(parties).post(add_party))
        .route(
            "/parties/{id}",
            get(party).post(update_party).delete(delete_party),
        )
        .route("/regional/indian-states", get(indian_states))
        .route("/units", get(units).post(add_unit))
        .route("/units/{name}", delete(delete_unit))
        .route("/item-groups", get(item_groups).post(add_item_group))
        .route(
            "/item-groups/{id}",
            post(update_item_group).delete(delete_item_group),
        )
        .route(
            "/payment-methods",
            get(payment_methods).post(add_payment_method),
        )
        .route(
            "/payment-methods/{id}",
            post(update_payment_method).delete(delete_payment_method),
        )
        .route("/currencies", get(currencies))
        .route("/payment-terms", get(payment_terms).post(add_payment_terms))
        .route(
            "/payment-terms/{id}",
            post(update_payment_terms).delete(delete_payment_terms),
        )
        .route("/payment-terms/{id}/schedule", get(payment_schedule))
        .route("/cost-centres", get(cost_centres).post(add_cost_centre))
        .route(
            "/cost-centres/{id}",
            post(update_cost_centre).delete(delete_cost_centre),
        )
        .route(
            "/accounting-dimensions",
            get(accounting_dimensions).post(add_accounting_dimension),
        )
        .route(
            "/accounting-dimensions/{id}",
            delete(delete_accounting_dimension),
        )
        .route(
            "/accounting-dimensions/{id}/values",
            post(add_dimension_value),
        )
        .route("/dimension-values/{id}", delete(delete_dimension_value))
        .route("/fiscal-years", get(fiscal_years).post(add_fiscal_year))
        .route("/fiscal-years/next", post(add_next_fiscal_year))
        .route("/fiscal-years/{id}", delete(delete_fiscal_year))
        .route("/fiscal-years/{id}/periods", post(add_monthly_periods))
        .route(
            "/accounting-periods",
            get(accounting_periods).post(add_accounting_period),
        )
        .route("/accounting-periods/{id}", delete(delete_accounting_period))
        .route(
            "/accounting-periods/{id}/close",
            post(close_accounting_period),
        )
        .route(
            "/accounting-periods/{id}/reopen",
            post(reopen_accounting_period),
        )
        .route(
            "/exchange-rates",
            get(exchange_rates)
                .post(set_exchange_rate)
                .delete(delete_exchange_rate),
        )
        .route("/exchange-rates/lookup", get(exchange_rate_lookup))
        .route("/taxes", get(taxes).post(add_tax))
        .route("/taxes/gst", post(add_gst_taxes))
        .route("/taxes/{id}", get(tax).post(update_tax).delete(delete_tax))
        .route("/items", get(items).post(add_item))
        .route(
            "/items/{id}",
            get(item).post(update_item).delete(delete_item),
        )
        .route("/company/countries", get(company_countries))
        .route("/company/defaults", get(company_defaults))
        .route("/company/setup", post(company_setup))
        .route("/resource/{doctype}", get(openapi::list_resource))
        .route("/resource/{doctype}/{name}", get(openapi::get_resource))
        .route("/openapi.json", get(openapi::openapi))
        .route("/session/password", post(auth::change_password))
        .route("/users", get(auth::list_users).post(auth::add_user))
        .route("/users/{id}", post(auth::change_user))
        .route("/tokens", get(auth::list_tokens).post(auth::add_token))
        .route("/tokens/{id}", delete(auth::revoke_token));
    let router = router
        .route("/payments", get(list_payments).post(add_payment))
        .route("/payments/preview", post(preview_payment))
        .route(
            "/payments/{id}",
            get(get_payment).post(update_payment).delete(delete_payment),
        )
        .route("/payments/{id}/submit", post(submit_payment))
        .route("/payments/{id}/cancel", post(cancel_payment));
    let router = invoice_routes(router, "/sales-invoices", InvoiceKind::Sales);
    invoice_routes(router, "/purchase-invoices", InvoiceKind::Purchase)
}

/// Where the built Leptos interface is served from. `trunk build` in `crates/ot-web`
/// writes it to `crates/ot-web/dist`.
fn ui_dir() -> PathBuf {
    env::var_os("OPENTALLY_UI_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("crates/ot-web/dist"))
}

const UI_MISSING: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>OpenTally</title>\
<body style=\"font-family:system-ui;max-width:40rem;margin:3rem auto;padding:0 1rem;line-height:1.5\">\
<h1>The new OpenTally interface is not built</h1>\
<p>Build it with <code>trunk build --release</code> in <code>crates/ot-web</code>, or set \
<code>OPENTALLY_UI_DIR</code> to a built copy. The <a href=\"/\">classic screens</a> keep working.</p></body></html>";

/// The Leptos interface at `/app/`. Unknown paths get its `index.html`.
fn ui_service(dir: PathBuf) -> Router<AppState> {
    let index = dir.join("index.html");
    if !index.is_file() {
        return Router::new()
            .route("/app", get(|| async { Html(UI_MISSING) }))
            .route("/app/", get(|| async { Html(UI_MISSING) }))
            .route("/app/{*rest}", get(|| async { Html(UI_MISSING) }));
    }
    let files = tower_http::services::ServeDir::new(dir)
        .fallback(tower_http::services::ServeFile::new(index));
    Router::new()
        .route(
            "/app",
            get(|| async { axum::response::Redirect::permanent("/app/") }),
        )
        .nest_service("/app/", files)
}

/// The MCP server at `/mcp`: stateless Streamable HTTP with JSON replies. The Host
/// header must be a loopback name or one listed in `OPENTALLY_MCP_ALLOWED_HOSTS`
/// (comma-separated), which guards a local book against DNS rebinding.
fn mcp_service(
    db: Database,
) -> rmcp::transport::streamable_http_server::StreamableHttpService<
    mcp::McpServer,
    rmcp::transport::streamable_http_server::session::local::LocalSessionManager,
> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };
    let mut hosts = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if let Ok(extra) = env::var("OPENTALLY_MCP_ALLOWED_HOSTS") {
        hosts.extend(
            extra
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_owned),
        );
    }
    let mut config = StreamableHttpServerConfig::default().with_allowed_hosts(hosts);
    config.legacy_session_mode = false;
    config.json_response = true;
    StreamableHttpService::new(
        move || Ok(mcp::McpServer::new(db.clone())),
        std::sync::Arc::new(LocalSessionManager::default()),
        config,
    )
}

fn router(state: AppState) -> Router {
    router_with_ui(state, ui_dir())
}

fn router_with_ui(state: AppState, ui: PathBuf) -> Router {
    let protected = Router::new()
        .merge(Router::new().nest("/api", book_routes()))
        .nest("/api/v1", book_routes())
        .nest_service("/mcp", mcp_service(state.db.clone()))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::guard,
        ));
    let public = Router::new()
        .route(
            "/api/v1/session",
            get(auth::session_state)
                .post(auth::sign_in)
                .delete(auth::sign_out),
        )
        .route("/api/v1/setup", post(auth::setup));
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../../../web/index.html")) }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../../../web/style.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../../web/app.js"),
                )
            }),
        )
        .route(
            "/books.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../../web/books.js"),
                )
            }),
        )
        .merge(ui_service(ui))
        .merge(public)
        .merge(protected)
        .with_state(state)
}

fn main() -> std::process::ExitCode {
    use clap::Parser;
    let cli = cli::Cli::parse();
    match &cli.command {
        None | Some(cli::Command::Serve) => {
            let path = cli::book_path(&cli);
            let result = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| e.into())
                .and_then(|runtime| runtime.block_on(serve(path)));
            match result {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("opentally: {error}");
                    std::process::ExitCode::FAILURE
                }
            }
        }
        Some(cli::Command::Mcp { server }) => {
            let result =
                mcp::bridge::BridgeConfig::from_environment(server.as_deref()).and_then(|config| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| e.to_string())?
                        .block_on(mcp::bridge::run(config))
                });
            match result {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("opentally mcp: {error}");
                    std::process::ExitCode::FAILURE
                }
            }
        }
        Some(command) => {
            match cli::run(&cli, command, &mut std::io::stdin().lock()) {
                Ok(output) => {
                    println!("{}", output.render(cli.json));
                    std::process::ExitCode::SUCCESS
                }
                Err(error) => {
                    // JSON errors go to stdout so a program reads one stream.
                    if cli.json {
                        println!("{}", error.render(true));
                    } else {
                        eprintln!("{}", error.render(false));
                    }
                    std::process::ExitCode::from(error.code as u8)
                }
            }
        }
    }
}

async fn serve(path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    let port = env::var("OPENTALLY_PORT")
        .or_else(|_| env::var("VOUCHER_PORT"))
        .map_or(Ok(3000), |port| port.parse::<u16>())?;
    let bind_addr = match env::var("OPENTALLY_BIND_ADDR") {
        Ok(addr) => addr
            .parse::<IpAddr>()
            .map_err(|err| format!("Invalid OPENTALLY_BIND_ADDR {addr:?}: {err}"))?,
        Err(env::VarError::NotPresent) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        Err(err) => return Err(format!("Cannot read OPENTALLY_BIND_ADDR: {err}").into()),
    };
    if let Some(backup) = ot_store::migrate::backup_before_migrating(&path)? {
        println!(
            "Backed up the book to {} before upgrading it",
            backup.display()
        );
    }
    let db = Database::start(Store::open(&path)?)
        .map_err(|_| "The book's database worker could not start.")?;
    let secure_cookies = matches!(
        env::var("OPENTALLY_SECURE_COOKIES").as_deref(),
        Ok("1" | "true")
    );
    let users = db
        .read(|store| store.user_count())
        .await
        .map_err(|_| "The book's users could not be read.")?;
    if users == 0 && !bind_addr.is_loopback() {
        println!(
            "No users exist yet, so only requests from this computer are accepted. \
             Create the first user before opening OpenTally to the network."
        );
    }
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(bind_addr, port)).await?;
    println!("OpenTally is running at http://{}", listener.local_addr()?);
    println!("Database: {}", path.display());
    axum::serve(
        listener,
        router(AppState::new(db.clone(), secure_cookies))
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    // Write everything into the book file, so it opens cleanly next time without
    // replaying a write-ahead log.
    if let Err(error) = db.write(|store| store.checkpoint()).await {
        eprintln!("The book could not be checkpointed on shutdown: {error:?}");
    }
    Ok(())
}

/// Ctrl+C, or SIGTERM as sent by `kill`, systemd and `docker stop`.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
