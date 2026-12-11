//! The `opentally` command line: start the server, or look after a book directly.
//!
//! Every command prints plain text, or JSON with `--json`, and exits with a stable code
//! so scripts and AI agents can rely on it (see [`ExitCode`]). Commands other than
//! `serve` open the book themselves, so stop a running server first.

use std::{
    fs,
    io::{BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
};

use clap::{Args, Parser, Subcommand};
use ot_core::auth::{Role, Scope};
use ot_store::{
    Store, StoreError,
    auth::{NewUserRecord, UserInfo, UserUpdate},
    migrate::{self, MigrationError},
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::{self, AuthError};

#[derive(Debug, Parser)]
#[command(
    name = "opentally",
    version,
    about = "OpenTally accounting server and book tools",
    long_about = "OpenTally accounting server and book tools.\n\n\
        Without a command, `opentally` starts the server (the same as `opentally serve`). \
        Other commands open the book directly, so stop a running server first."
)]
pub struct Cli {
    /// The book file. Defaults to $OPENTALLY_DB, then $VOUCHER_DB, then data/vouchers.duckdb.
    #[arg(long, global = true, value_name = "FILE")]
    pub db: Option<PathBuf>,

    /// Print JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the web server (the default). Configured by OPENTALLY_* environment variables.
    Serve,
    /// Apply pending schema upgrades, keeping a backup copy first.
    Migrate,
    /// Show the book's company, schema version and number of users.
    Info,
    /// Manage users.
    #[command(subcommand)]
    User(UserCommand),
    /// Manage API tokens.
    #[command(subcommand)]
    Token(TokenCommand),
    /// Run a stdio MCP server for Claude Desktop, Claude Code and other MCP clients.
    /// It relays to a running OpenTally; set OPENTALLY_PORT, OPENTALLY_API_TOKEN and
    /// OPENTALLY_MCP_WRITES=1 as needed.
    Mcp {
        /// Relay to this OpenTally instead of http://127.0.0.1:$OPENTALLY_PORT.
        #[arg(long, value_name = "URL")]
        server: Option<String>,
    },
    /// Chart of accounts templates.
    #[command(subcommand)]
    Chart(ChartCommand),
    /// Number series that name documents, e.g. SINV-1001.
    #[command(subcommand)]
    Series(SeriesCommand),
    /// Customers and suppliers.
    #[command(subcommand)]
    Party(PartyCommand),
    /// Items you buy and sell.
    #[command(subcommand)]
    Item(ItemCommand),
    /// Units of measure.
    #[command(subcommand)]
    Unit(UnitCommand),
    /// Tax templates, e.g. GST-18.
    #[command(subcommand)]
    Tax(TaxCommand),
    /// Exchange rates between currencies.
    #[command(subcommand)]
    Rate(RateCommand),
    /// Fiscal years.
    #[command(subcommand, name = "fiscal-year")]
    FiscalYear(FiscalYearCommand),
    /// Accounting periods: close a month to refuse postings dated in it.
    #[command(subcommand)]
    Period(PeriodCommand),
    /// Cost centres, as a tree under the company.
    #[command(subcommand, name = "cost-centre")]
    CostCentre(CostCentreCommand),
    /// Accounting dimensions such as Branch or Project, and their values.
    #[command(subcommand)]
    Dimension(DimensionCommand),
    /// Payment terms: when invoices fall due.
    #[command(subcommand)]
    Terms(TermsCommand),
    /// Sales and purchase invoices: draft, preview, submit, cancel.
    #[command(subcommand)]
    Invoice(InvoiceCommand),
    /// Payments received and made, settled against invoices.
    #[command(subcommand)]
    Payment(PaymentCommand),
    /// Payment methods: cash, bank and transfers.
    #[command(subcommand, name = "payment-method")]
    PaymentMethod(PaymentMethodCommand),
    /// Copy the book to a backup file.
    Backup {
        /// Where to write the copy.
        to: PathBuf,
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
    },
    /// Replace the book with a backup. The current book is kept as <book>.before-restore.
    Restore {
        /// The backup file to restore.
        from: PathBuf,
        /// Confirm that the current book should be replaced.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ItemCommand {
    /// List items, optionally those matching text in the name, code, HSN or barcode.
    List {
        #[arg(long)]
        search: Option<String>,
    },
    /// Add an item. Its sales and purchase accounts come from the company defaults.
    Add {
        name: String,
        /// product or service (default product).
        #[arg(long = "type", default_value = "product")]
        item_type: String,
        /// The unit it is counted in (default Unit).
        #[arg(long)]
        unit: Option<String>,
        /// The rate in the company currency, e.g. 125.50.
        #[arg(long)]
        rate: Option<String>,
        /// The HSN/SAC code.
        #[arg(long)]
        hsn: Option<String>,
    },
    /// Delete an item by its ID, as `item list --json` shows it.
    Delete { id: i64 },
}

#[derive(Debug, Subcommand)]
pub enum CostCentreCommand {
    /// Show the cost centre tree.
    List,
    /// Add a cost centre under a group, by the group's name.
    Add {
        name: String,
        /// The group it goes under (default: the company root).
        #[arg(long)]
        under: Option<String>,
        /// Make it a group that holds other centres.
        #[arg(long)]
        group: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DimensionCommand {
    /// List the dimensions and their values.
    List,
    /// Add a dimension, e.g. Branch.
    Add { name: String },
    /// Add a value to a dimension, e.g. `dimension add-value Branch Surat`.
    AddValue { dimension: String, value: String },
}

#[derive(Debug, Subcommand)]
pub enum InvoiceCommand {
    /// List invoices, newest first.
    List {
        /// Purchase invoices instead of sales invoices.
        #[arg(long)]
        purchase: bool,
    },
    /// Show one invoice by its name, e.g. SINV-1001.
    Show {
        name: String,
        #[arg(long)]
        purchase: bool,
    },
    /// Work out an invoice from JSON on standard input, without saving it.
    Preview {
        #[arg(long)]
        purchase: bool,
    },
    /// Save a draft invoice from JSON on standard input, e.g.
    /// {"party_id": 1, "date": "2026-05-10", "items": [{"item_id": 2, "quantity": "3"}]}.
    Draft {
        #[arg(long)]
        purchase: bool,
    },
    /// Submit a draft invoice and post it to the ledger.
    Submit {
        name: String,
        #[arg(long)]
        purchase: bool,
    },
    /// Cancel a submitted invoice and its ledger entries.
    Cancel {
        name: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        purchase: bool,
    },
    /// Save a draft return (credit or debit note) of what an invoice has not had back.
    Return {
        name: String,
        /// The return's date, YYYY-MM-DD (today if not given).
        #[arg(long)]
        date: Option<String>,
        #[arg(long)]
        purchase: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PaymentCommand {
    /// List payments, newest first.
    List,
    /// Show one payment by its name, e.g. PAY-1001.
    Show { name: String },
    /// Work out a payment from JSON on standard input, without saving it.
    Preview,
    /// Save a draft payment from JSON on standard input, e.g.
    /// {"date": "2026-05-20", "payment_method_id": 1, "allocations": [{"invoice_id": 3}]}.
    Draft,
    /// Submit a draft payment: post it and settle its invoices.
    Submit { name: String },
    /// Cancel a submitted payment; its invoices owe the amounts again.
    Cancel {
        name: String,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TermsCommand {
    /// List the payment terms.
    List,
    /// Show when an invoice would fall due under some terms.
    Schedule {
        /// The terms' name, e.g. "Net 30".
        terms: String,
        /// The invoice amount.
        amount: String,
        /// The invoice date, YYYY-MM-DD (today if not given).
        #[arg(long)]
        date: Option<String>,
    },
}

fn centre_lines(
    centres: &[ot_store::cost_centres::CostCentre],
    parent: Option<i64>,
    depth: usize,
    out: &mut Vec<String>,
) {
    for centre in centres.iter().filter(|c| c.parent_id == parent) {
        out.push(format!(
            "{}{}{}",
            "  ".repeat(depth),
            centre.name,
            if centre.is_group { "/" } else { "" }
        ));
        if depth < 32 {
            centre_lines(centres, Some(centre.id), depth + 1, out);
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum FiscalYearCommand {
    /// List the fiscal years.
    List,
    /// Add the year after the latest one.
    Next,
}

#[derive(Debug, Subcommand)]
pub enum PeriodCommand {
    /// List the accounting periods.
    List,
    /// Add a period for each month of a fiscal year, by its name, e.g. 2026-2027.
    Months { fiscal_year: String },
    /// Close a period by its name, e.g. "Apr 2026". Postings dated in it are refused.
    Close { name: String },
    /// Reopen a closed period.
    Reopen { name: String },
}

fn period_id(store: &Store, name: &str) -> Result<i64, CliError> {
    store
        .accounting_periods()?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
        .map(|p| p.id)
        .ok_or_else(|| {
            CliError::new(
                ExitCode::Missing,
                format!("No accounting period named {name}."),
            )
        })
}

fn period_text(p: &ot_store::periods::AccountingPeriod) -> String {
    format!(
        "{:<12} {} to {}{}",
        p.name,
        p.start_date,
        p.end_date,
        if p.closed { "  (closed)" } else { "" }
    )
}

#[derive(Debug, Subcommand)]
pub enum RateCommand {
    /// List the recorded rates, newest first.
    List,
    /// Record that one FROM is RATE TO on a date (today if not given).
    Set {
        from: String,
        to: String,
        rate: String,
        /// YYYY-MM-DD.
        #[arg(long)]
        date: Option<String>,
    },
    /// Show the rate to use on a date: the latest on or before it.
    Get {
        from: String,
        to: String,
        /// YYYY-MM-DD (today if not given).
        #[arg(long)]
        date: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PaymentMethodCommand {
    /// List the payment methods.
    List,
}

#[derive(Debug, Subcommand)]
pub enum TaxCommand {
    /// List the tax templates with their rows.
    List,
    /// Add India's GST ledgers and taxes (GST, IGST and exempt at each rate). Existing
    /// ones are kept, so it is safe to run again.
    AddGst,
}

fn tax_text(tax: &ot_store::taxes::Tax) -> String {
    let rows = tax
        .details
        .iter()
        .map(|d| format!("{} {}%", d.ledger_name, d.rate))
        .collect::<Vec<_>>()
        .join(" + ");
    format!("{:<16} {:>6}%  {rows}", tax.name, tax.total_rate)
}

#[derive(Debug, Subcommand)]
pub enum UnitCommand {
    /// List the units of measure.
    List,
    /// Add a unit of measure.
    Add {
        name: String,
        /// Quantities in this unit must be whole numbers.
        #[arg(long)]
        whole: bool,
    },
}

fn item_text(item: &ot_store::items::Item) -> String {
    format!(
        "{:>5}  {:<32} {:>12} per {:<6} {}",
        item.id,
        item.name,
        item.rate,
        item.unit,
        item.hsn_code.as_deref().unwrap_or("")
    )
}

#[derive(Debug, Subcommand)]
pub enum PartyCommand {
    /// List parties, optionally only customers or suppliers, or those matching text.
    List {
        /// customer (includes both), supplier (includes both) or both.
        #[arg(long)]
        role: Option<String>,
        /// Text in the name, email, phone or GSTIN.
        #[arg(long)]
        search: Option<String>,
    },
    /// Add a party. Its default account and currency come from the company settings.
    Add {
        name: String,
        /// customer, supplier or both (default both).
        #[arg(long, default_value = "both")]
        role: String,
        /// A GSTIN makes the party a registered regular GST party.
        #[arg(long)]
        gstin: Option<String>,
        #[arg(long)]
        email: Option<String>,
        #[arg(long)]
        phone: Option<String>,
    },
    /// Delete a party by its ID, as `party list --json` shows it.
    Delete { id: i64 },
}

fn party_role(text: &str) -> Result<ot_store::parties::PartyRole, CliError> {
    serde_json::from_value(json!(text)).map_err(|_| {
        CliError::new(
            ExitCode::Invalid,
            format!("Unknown role {text}; use customer, supplier or both."),
        )
    })
}

fn party_text(party: &ot_store::parties::Party) -> String {
    format!(
        "{:>5}  {:<32} {:<9} {}",
        party.id,
        party.name,
        party.role.key(),
        party.gstin.as_deref().unwrap_or("")
    )
}

#[derive(Debug, Subcommand)]
pub enum SeriesCommand {
    /// List the number series and the next name each will give.
    List,
    /// Add a number series. The first series of a document type becomes its default.
    Add {
        /// The prefix, e.g. GST-26-. It cannot contain / = ? & %.
        prefix: String,
        /// The document type: journal_entry, payment, sales_invoice, purchase_invoice,
        /// sales_quote, purchase_receipt, shipment, stock_movement or pricing_rule.
        #[arg(long = "type", value_name = "TYPE")]
        reference_type: String,
        /// The first number (default 1001).
        #[arg(long)]
        start: Option<u64>,
        /// How many digits to pad the number to (default 4).
        #[arg(long)]
        pad: Option<u8>,
        /// Make it the default series for its document type.
        #[arg(long)]
        default: bool,
    },
    /// Change a series' start, padding, or make it the default for its type.
    Set {
        prefix: String,
        #[arg(long)]
        start: Option<u64>,
        #[arg(long)]
        pad: Option<u8>,
        #[arg(long)]
        default: bool,
    },
    /// Delete a series that has not named any document and is not a default.
    Delete { prefix: String },
}

fn series_text(row: &ot_store::series::SeriesRow) -> String {
    format!(
        "{:<18} {:<16} next {}{}",
        row.prefix,
        row.reference_label,
        row.next_name,
        if row.is_default { "  (default)" } else { "" }
    )
}

#[derive(Debug, Subcommand)]
pub enum ChartCommand {
    /// List the chart templates a book can start from.
    List,
    /// Add a template's groups and ledgers to the book. Existing ones are kept.
    Apply {
        /// The template's name, as `chart list` shows it.
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Add a user. The password is read from standard input.
    Add(NewUserArgs),
    /// List users.
    List,
    /// Change a user's name, roles, access or password.
    Set(SetUserArgs),
}

#[derive(Debug, Args)]
pub struct NewUserArgs {
    pub username: String,
    /// Full name, shown in the app and in voucher history.
    #[arg(long = "name")]
    pub full_name: String,
    /// A role; repeat for more. One of system_manager, books_manager, books_user,
    /// books_cashier, viewer.
    #[arg(long = "role", required = true, value_parser = parse_role)]
    pub roles: Vec<Role>,
}

#[derive(Debug, Args)]
pub struct SetUserArgs {
    pub username: String,
    #[arg(long = "name")]
    pub full_name: Option<String>,
    /// Replace the user's roles; repeat for more.
    #[arg(long = "role", value_parser = parse_role)]
    pub roles: Vec<Role>,
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    #[arg(long)]
    pub disable: bool,
    /// Read a new password from standard input.
    #[arg(long)]
    pub password: bool,
}

#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Create an API token for a user. The secret is shown once.
    Create {
        /// The user the token acts for.
        #[arg(long)]
        user: String,
        /// A name to recognise the token by, e.g. "Claude Desktop".
        #[arg(long)]
        name: String,
        /// read, draft, submit or admin.
        #[arg(long, value_parser = parse_scope, default_value = "read")]
        scope: Scope,
    },
    /// List tokens, optionally for one user.
    List {
        #[arg(long)]
        user: Option<String>,
    },
    /// Revoke a token by its id.
    Revoke { id: i64 },
}

fn parse_role(text: &str) -> Result<Role, String> {
    Role::from_key(text).ok_or_else(|| {
        format!(
            "unknown role {text:?}; use one of {}",
            Role::ALL.map(Role::key).join(", ")
        )
    })
}

fn parse_scope(text: &str) -> Result<Scope, String> {
    Scope::from_key(text)
        .ok_or_else(|| format!("unknown scope {text:?}; use read, draft, submit or admin"))
}

/// Exit codes. Clap itself exits with 2 for a usage error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Failed = 1,
    Invalid = 3,
    Conflict = 4,
    Missing = 5,
    /// The book is open in another process, usually a running server.
    BookInUse = 6,
}

#[derive(Debug)]
pub struct CliError {
    pub code: ExitCode,
    pub message: String,
}

impl CliError {
    fn new(code: ExitCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// The error as printed: text, or `{"error": ..., "code": ...}` with `--json`.
    pub fn render(&self, as_json: bool) -> String {
        if as_json {
            json!({"error": self.message, "code": self.code as i32}).to_string()
        } else {
            format!("opentally: {}", self.message)
        }
    }
}

impl From<StoreError> for CliError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Invalid(message) => Self::new(ExitCode::Invalid, message),
            StoreError::Conflict(message) => Self::new(ExitCode::Conflict, message),
            StoreError::Missing(message) => Self::new(ExitCode::Missing, message),
            StoreError::Database(error) => database_error(&error.to_string()),
            StoreError::Unavailable => Self::new(ExitCode::Failed, "The book is unavailable."),
        }
    }
}

impl From<MigrationError> for CliError {
    fn from(error: MigrationError) -> Self {
        match error {
            MigrationError::Database(error) => database_error(&error.to_string()),
            other => Self::new(ExitCode::Failed, other.to_string()),
        }
    }
}

impl From<AuthError> for CliError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Invalid(message) => Self::new(ExitCode::Invalid, message),
            AuthError::Store(error) => error.into(),
            other => Self::new(ExitCode::Failed, format!("{other:?}")),
        }
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ExitCode::Failed, error.to_string())
    }
}

fn database_error(text: &str) -> CliError {
    if text.contains("Could not set lock") || text.contains("Conflicting lock") {
        CliError::new(
            ExitCode::BookInUse,
            "The book is open in another program, probably a running OpenTally server. Stop it and try again.",
        )
    } else {
        CliError::new(ExitCode::Failed, format!("Database error: {text}"))
    }
}

/// The book path from `--db` or the environment.
pub fn book_path(cli: &Cli) -> PathBuf {
    cli.db
        .clone()
        .or_else(|| std::env::var_os("OPENTALLY_DB").map(PathBuf::from))
        .or_else(|| std::env::var_os("VOUCHER_DB").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("data/vouchers.duckdb"))
}

/// The result of a command: text for people and a JSON value for programs.
#[derive(Debug)]
pub struct Output {
    pub text: String,
    pub value: Value,
}

impl Output {
    fn new(text: impl Into<String>, value: impl Serialize) -> Self {
        Self {
            text: text.into(),
            value: serde_json::to_value(value).unwrap_or(Value::Null),
        }
    }

    pub fn render(&self, as_json: bool) -> String {
        if as_json {
            self.value.to_string()
        } else {
            self.text.clone()
        }
    }
}

/// Opens a book that must already exist, upgrading it if needed.
fn open_existing(path: &Path) -> Result<Store, CliError> {
    if !path.is_file() {
        return Err(CliError::new(
            ExitCode::Missing,
            format!("There is no book at {}.", path.display()),
        ));
    }
    migrate::backup_before_migrating(path)?;
    Ok(Store::open(path)?)
}

/// Runs a command other than `serve`. `input` supplies passwords.
pub fn run(cli: &Cli, command: &Command, input: &mut dyn BufRead) -> Result<Output, CliError> {
    let path = book_path(cli);
    match command {
        Command::Serve | Command::Mcp { .. } => unreachable!("handled by main"),
        Command::Migrate => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            let before = if path.exists() {
                migrate::file_version(&path)?
            } else {
                0
            };
            let backup = migrate::backup_before_migrating(&path)?;
            let store = Store::open(&path)?;
            let after = store.schema_version()?;
            let text = match &backup {
                _ if before == after => {
                    format!("The book is up to date at schema version {after}.")
                }
                Some(copy) => format!(
                    "Upgraded the book from schema version {before} to {after}. The old book is at {}.",
                    copy.display()
                ),
                None => format!("Created a new book at schema version {after}."),
            };
            Ok(Output::new(
                text,
                json!({"book": path, "from_version": before, "to_version": after, "backup": backup}),
            ))
        }
        Command::Info => {
            let store = open_existing(&path)?;
            let settings = serde_json::to_value(store.settings()?).unwrap_or(Value::Null);
            let version = store.schema_version()?;
            let users = store.user_count()?;
            let company = settings["company_name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok(Output::new(
                format!(
                    "Book: {}\nCompany: {company}\nSchema version: {version}\nUsers: {users}",
                    path.display()
                ),
                json!({"book": path, "company": company, "schema_version": version,
                       "users": users, "settings": settings}),
            ))
        }
        Command::User(user) => run_user(&path, user, input),
        Command::Chart(ChartCommand::List) => {
            let charts = ot_core::accounts::charts();
            let text = charts
                .iter()
                .map(|c| format!("{:<4} {}", c.country_code, c.name))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &charts))
        }
        Command::Chart(ChartCommand::Apply { name }) => {
            let mut store = open_existing(&path)?;
            let applied = store.apply_chart(name)?;
            Ok(Output::new(
                format!(
                    "Applied {}: {} groups and {} ledgers created, {} ledgers placed in groups.",
                    applied.chart,
                    applied.groups_created,
                    applied.ledgers_created,
                    applied.ledgers_placed
                ),
                &applied,
            ))
        }
        Command::Item(ItemCommand::List { search }) => {
            let filter = ot_store::items::ItemFilter {
                group_id: None,
                q: search.clone(),
            };
            let rows = open_existing(&path)?.items(&filter)?;
            let text = rows.iter().map(item_text).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Item(ItemCommand::Add {
            name,
            item_type,
            unit,
            rate,
            hsn,
        }) => {
            let item_type = serde_json::from_value(json!(item_type)).map_err(|_| {
                CliError::new(
                    ExitCode::Invalid,
                    format!("Unknown item type {item_type}; use product or service."),
                )
            })?;
            let input = ot_store::items::ItemInput {
                name: name.clone(),
                item_type,
                unit: unit.clone(),
                rate: rate.clone(),
                hsn_code: hsn.clone(),
                ..Default::default()
            };
            let item = open_existing(&path)?.add_item(input)?;
            Ok(Output::new(
                format!("Added {}", item_text(&item).trim_start()),
                &item,
            ))
        }
        Command::Item(ItemCommand::Delete { id }) => {
            open_existing(&path)?.delete_item(*id)?;
            Ok(Output::new(
                format!("Deleted item {id}."),
                json!({"deleted": id}),
            ))
        }
        Command::CostCentre(CostCentreCommand::List) => {
            let rows = open_existing(&path)?.cost_centres()?;
            let mut lines = Vec::new();
            centre_lines(&rows, None, 0, &mut lines);
            Ok(Output::new(lines.join("\n"), &rows))
        }
        Command::CostCentre(CostCentreCommand::Add { name, under, group }) => {
            let mut store = open_existing(&path)?;
            let centres = store.cost_centres()?;
            let parent = match under {
                Some(under) => centres
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(under.trim()))
                    .ok_or_else(|| {
                        CliError::new(ExitCode::Missing, format!("No cost centre named {under}."))
                    })?,
                None => centres
                    .iter()
                    .find(|c| c.parent_id.is_none())
                    .ok_or_else(|| {
                        CliError::new(ExitCode::Missing, "The book has no root cost centre.")
                    })?,
            };
            let centre = store.add_cost_centre(ot_store::cost_centres::CostCentreInput {
                name: name.clone(),
                parent_id: Some(parent.id),
                is_group: *group,
                ..Default::default()
            })?;
            Ok(Output::new(
                format!("Added cost centre {} under {}.", centre.name, parent.name),
                &centre,
            ))
        }
        Command::Dimension(DimensionCommand::List) => {
            let rows = open_existing(&path)?.accounting_dimensions()?;
            let text = rows
                .iter()
                .map(|d| {
                    let values = d.values.iter().map(|v| v.name.as_str()).collect::<Vec<_>>();
                    format!("{}: {}", d.name, values.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Dimension(DimensionCommand::Add { name }) => {
            let dimension = open_existing(&path)?.add_accounting_dimension(
                ot_store::cost_centres::NameInput { name: name.clone() },
            )?;
            Ok(Output::new(
                format!("Added the dimension {}.", dimension.name),
                &dimension,
            ))
        }
        Command::Dimension(DimensionCommand::AddValue { dimension, value }) => {
            let mut store = open_existing(&path)?;
            let id = store
                .accounting_dimensions()?
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(dimension.trim()))
                .map(|d| d.id)
                .ok_or_else(|| {
                    CliError::new(
                        ExitCode::Missing,
                        format!("No dimension named {dimension}."),
                    )
                })?;
            let saved = store.add_dimension_value(
                id,
                ot_store::cost_centres::NameInput {
                    name: value.clone(),
                },
            )?;
            Ok(Output::new(
                format!("Added {value} to {}.", saved.name),
                &saved,
            ))
        }
        Command::Invoice(command) => invoice_command(&path, command, input),
        Command::Payment(command) => payment_command(&path, command, input),
        Command::Terms(TermsCommand::List) => {
            let rows = open_existing(&path)?.payment_terms()?;
            let text = rows
                .iter()
                .map(|t| {
                    let parts = t
                        .terms
                        .iter()
                        .map(|term| match term.due_basis {
                            ot_core::payment_terms::DueBasis::DaysAfterInvoice => format!(
                                "{}% in {} days",
                                term.invoice_portion.normalize(),
                                term.credit_days
                            ),
                            ot_core::payment_terms::DueBasis::DaysAfterMonthEnd => format!(
                                "{}% {} days after month end",
                                term.invoice_portion.normalize(),
                                term.credit_days
                            ),
                            ot_core::payment_terms::DueBasis::MonthsAfterMonthEnd => format!(
                                "{}% at the end of month +{}",
                                term.invoice_portion.normalize(),
                                term.credit_months
                            ),
                        })
                        .collect::<Vec<_>>();
                    format!("{:<20} {}", t.name, parts.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Terms(TermsCommand::Schedule {
            terms,
            amount,
            date,
        }) => {
            let store = open_existing(&path)?;
            let id = store
                .payment_terms()?
                .into_iter()
                .find(|t| t.name.eq_ignore_ascii_case(terms.trim()))
                .map(|t| t.id)
                .ok_or_else(|| {
                    CliError::new(
                        ExitCode::Missing,
                        format!("No payment terms named {terms}."),
                    )
                })?;
            let date = date
                .clone()
                .unwrap_or_else(|| ot_core::setup::today_utc().to_string());
            let plan = store.payment_schedule(
                id,
                &ot_store::payment_terms::ScheduleQuery {
                    date,
                    amount: amount.clone(),
                },
            )?;
            let text = plan
                .iter()
                .map(|p| format!("{}  {:>14}  ({}%)", p.due_date, p.amount, p.invoice_portion))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &plan))
        }
        Command::FiscalYear(FiscalYearCommand::List) => {
            let rows = open_existing(&path)?.fiscal_years()?;
            let text = rows
                .iter()
                .map(|y| {
                    format!(
                        "{:<10} {} to {}{}",
                        y.name,
                        y.start_date,
                        y.end_date,
                        if y.is_short_year {
                            "  (short year)"
                        } else {
                            ""
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::FiscalYear(FiscalYearCommand::Next) => {
            let year = open_existing(&path)?.add_next_fiscal_year()?;
            Ok(Output::new(
                format!(
                    "Added fiscal year {}: {} to {}.",
                    year.name, year.start_date, year.end_date
                ),
                &year,
            ))
        }
        Command::Period(PeriodCommand::List) => {
            let rows = open_existing(&path)?.accounting_periods()?;
            let text = rows.iter().map(period_text).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Period(PeriodCommand::Months { fiscal_year }) => {
            let mut store = open_existing(&path)?;
            let year = store
                .fiscal_years()?
                .into_iter()
                .find(|y| y.name == fiscal_year.trim())
                .ok_or_else(|| {
                    CliError::new(
                        ExitCode::Missing,
                        format!("No fiscal year named {fiscal_year}."),
                    )
                })?;
            let added = store.add_monthly_periods(year.id)?;
            Ok(Output::new(
                format!("Added {} monthly periods to {}.", added.len(), year.name),
                &added,
            ))
        }
        Command::Period(PeriodCommand::Close { name }) => {
            let mut store = open_existing(&path)?;
            let id = period_id(&store, name)?;
            let period = store.close_accounting_period(id, ot_core::setup::today_utc())?;
            Ok(Output::new(
                format!("Closed {}.", period_text(&period)),
                &period,
            ))
        }
        Command::Period(PeriodCommand::Reopen { name }) => {
            let mut store = open_existing(&path)?;
            let id = period_id(&store, name)?;
            let period = store.reopen_accounting_period(id)?;
            Ok(Output::new(
                format!("Reopened {}.", period_text(&period)),
                &period,
            ))
        }
        Command::Rate(RateCommand::List) => {
            let rows = open_existing(&path)?.exchange_rates(&Default::default())?;
            let text = rows
                .iter()
                .map(|r| {
                    format!(
                        "{}  1 {} = {} {}",
                        r.date, r.from_currency, r.rate, r.to_currency
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Rate(RateCommand::Set {
            from,
            to,
            rate,
            date,
        }) => {
            let date = date
                .clone()
                .unwrap_or_else(|| ot_core::setup::today_utc().to_string());
            let saved = open_existing(&path)?.set_exchange_rate(
                ot_store::exchange_rates::ExchangeRate {
                    from_currency: from.clone(),
                    to_currency: to.clone(),
                    date,
                    rate: rate.clone(),
                },
            )?;
            Ok(Output::new(
                format!(
                    "Recorded 1 {} = {} {} on {}.",
                    saved.from_currency, saved.rate, saved.to_currency, saved.date
                ),
                &saved,
            ))
        }
        Command::Rate(RateCommand::Get { from, to, date }) => {
            let date = date
                .clone()
                .unwrap_or_else(|| ot_core::setup::today_utc().to_string());
            let query = ot_store::exchange_rates::RateQuery {
                from: from.clone(),
                to: to.clone(),
                date: date.clone(),
            };
            let found = open_existing(&path)?
                .exchange_rate_on(&query)?
                .ok_or_else(|| {
                    CliError::new(
                        ExitCode::Missing,
                        format!(
                            "No {} to {} rate is recorded on or before {date}.",
                            from.to_uppercase(),
                            to.to_uppercase()
                        ),
                    )
                })?;
            Ok(Output::new(
                format!(
                    "1 {} = {} {} (rate of {}{})",
                    from.to_uppercase(),
                    found.rate,
                    to.to_uppercase(),
                    found.date,
                    if found.inverted {
                        ", from the opposite pair"
                    } else {
                        ""
                    }
                ),
                &found,
            ))
        }
        Command::PaymentMethod(PaymentMethodCommand::List) => {
            let rows = open_existing(&path)?.payment_methods()?;
            let text = rows
                .iter()
                .map(|m| {
                    format!(
                        "{:<16} {:<9} {}",
                        m.name,
                        m.method_type.key(),
                        m.ledger_name.as_deref().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Tax(TaxCommand::List) => {
            let rows = open_existing(&path)?.taxes()?;
            let text = rows.iter().map(tax_text).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Tax(TaxCommand::AddGst) => {
            let mut store = open_existing(&path)?;
            let before = store.taxes()?.len();
            let rows = store.add_gst_taxes()?;
            Ok(Output::new(
                format!(
                    "Added {} GST taxes; the book now has {}.",
                    rows.len() - before,
                    rows.len()
                ),
                &rows,
            ))
        }
        Command::Unit(UnitCommand::List) => {
            let rows = open_existing(&path)?.units()?;
            let text = rows
                .iter()
                .map(|u| format!("{}{}", u.name, if u.is_whole { "  (whole)" } else { "" }))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Unit(UnitCommand::Add { name, whole }) => {
            let unit = open_existing(&path)?.add_unit(ot_store::items::NewUnit {
                name: name.clone(),
                is_whole: *whole,
            })?;
            Ok(Output::new(format!("Added unit {}.", unit.name), &unit))
        }
        Command::Party(PartyCommand::List { role, search }) => {
            let filter = ot_store::parties::PartyFilter {
                role: role.as_deref().map(party_role).transpose()?,
                q: search.clone(),
            };
            let rows = open_existing(&path)?.parties(&filter)?;
            let text = rows.iter().map(party_text).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Party(PartyCommand::Add {
            name,
            role,
            gstin,
            email,
            phone,
        }) => {
            let input = ot_store::parties::PartyInput {
                name: name.clone(),
                role: party_role(role)?,
                gst_type: if gstin.is_some() {
                    ot_store::parties::GstType::RegisteredRegular
                } else {
                    ot_store::parties::GstType::Unregistered
                },
                gstin: gstin.clone(),
                email: email.clone(),
                phone: phone.clone(),
                ..Default::default()
            };
            let party = open_existing(&path)?.add_party(input)?;
            Ok(Output::new(
                format!("Added {}", party_text(&party).trim_start()),
                &party,
            ))
        }
        Command::Party(PartyCommand::Delete { id }) => {
            open_existing(&path)?.delete_party(*id)?;
            Ok(Output::new(
                format!("Deleted party {id}."),
                json!({"deleted": id}),
            ))
        }
        Command::Series(SeriesCommand::List) => {
            let rows = open_existing(&path)?.number_series()?;
            let text = rows.iter().map(series_text).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        Command::Series(SeriesCommand::Add {
            prefix,
            reference_type,
            start,
            pad,
            default,
        }) => {
            let kind = ot_core::series::SeriesType::from_key(reference_type).ok_or_else(|| {
                CliError::new(
                    ExitCode::Invalid,
                    format!(
                        "Unknown document type {reference_type}; see `opentally series add --help`."
                    ),
                )
            })?;
            let row = open_existing(&path)?.add_number_series(ot_store::series::NewSeries {
                prefix: prefix.clone(),
                reference_type: kind,
                start: *start,
                pad_zeros: *pad,
                make_default: *default,
            })?;
            Ok(Output::new(format!("Added {}", series_text(&row)), &row))
        }
        Command::Series(SeriesCommand::Set {
            prefix,
            start,
            pad,
            default,
        }) => {
            let row = open_existing(&path)?.update_number_series(
                prefix,
                ot_store::series::SeriesUpdate {
                    start: *start,
                    pad_zeros: *pad,
                    make_default: default.then_some(true),
                },
            )?;
            Ok(Output::new(format!("Updated {}", series_text(&row)), &row))
        }
        Command::Series(SeriesCommand::Delete { prefix }) => {
            open_existing(&path)?.delete_number_series(prefix)?;
            Ok(Output::new(
                format!("Deleted number series {prefix}."),
                json!({"deleted": prefix}),
            ))
        }
        Command::Token(token) => run_token(&path, token),
        Command::Backup { to, force } => {
            let store = open_existing(&path)?;
            if to.exists() && !force {
                return Err(CliError::new(
                    ExitCode::Conflict,
                    format!("{} exists. Use --force to replace it.", to.display()),
                ));
            }
            store.checkpoint()?;
            drop(store);
            fs::copy(&path, to)?;
            let version = migrate::file_version(to)?;
            Ok(Output::new(
                format!(
                    "Backed up {} to {} (schema version {version}).",
                    path.display(),
                    to.display()
                ),
                json!({"book": path, "backup": to, "schema_version": version}),
            ))
        }
        Command::Restore { from, yes } => {
            if !yes {
                return Err(CliError::new(
                    ExitCode::Invalid,
                    "Restoring replaces the current book. Add --yes to confirm.",
                ));
            }
            if !from.is_file() {
                return Err(CliError::new(
                    ExitCode::Missing,
                    format!("There is no backup at {}.", from.display()),
                ));
            }
            // Refuses a file that is not an OpenTally book, or one from a newer version.
            let version = migrate::file_version(from)?;
            if version > migrate::MIGRATIONS.last().map_or(0, |m| m.version) {
                return Err(MigrationError::TooNew { version }.into());
            }
            let kept = if path.exists() {
                // Fails with "book in use" if a server has it open.
                Store::open(&path)?.checkpoint()?;
                let kept = PathBuf::from(format!("{}.before-restore", path.display()));
                fs::copy(&path, &kept)?;
                Some(kept)
            } else {
                None
            };
            let wal = PathBuf::from(format!("{}.wal", path.display()));
            let _ = fs::remove_file(wal);
            fs::copy(from, &path)?;
            let restored = Store::open(&path)?.schema_version()?;
            Ok(Output::new(
                format!(
                    "Restored {} from {}.{}",
                    path.display(),
                    from.display(),
                    kept.as_ref()
                        .map(|k| format!(" The previous book is at {}.", k.display()))
                        .unwrap_or_default()
                ),
                json!({"book": path, "from": from, "previous": kept, "schema_version": restored}),
            ))
        }
    }
}

fn invoice_kind(purchase: bool) -> ot_store::invoices::InvoiceKind {
    if purchase {
        ot_store::invoices::InvoiceKind::Purchase
    } else {
        ot_store::invoices::InvoiceKind::Sales
    }
}

fn invoice_line(invoice: &ot_store::invoices::Invoice) -> String {
    format!(
        "{:<12} {}  {:<24} {:>14} {}  {}",
        invoice.name.as_deref().unwrap_or("(preview)"),
        invoice.date,
        invoice.party_name,
        invoice.grand_total,
        invoice.currency,
        invoice.status
    )
}

fn invoice_detail(invoice: &ot_store::invoices::Invoice) -> String {
    let mut lines = vec![invoice_line(invoice)];
    if let Some(original) = &invoice.return_against_name {
        lines.push(format!("  Return against {original}"));
    }
    for row in &invoice.items {
        lines.push(format!(
            "  {:<24} {:>8} {:<6} x {:>12} = {:>14}",
            row.item_name, row.quantity, row.unit, row.rate, row.amount
        ));
    }
    let discount: ot_core::money::Decimal = invoice.total_discount.parse().unwrap_or_default();
    if !discount.is_zero() {
        lines.push(format!(
            "  {:<55} -{:>13}",
            "Discount", invoice.total_discount
        ));
    }
    for tax in &invoice.taxes {
        let label = match &tax.rate {
            Some(rate) => format!("{} {rate}%", tax.ledger_name),
            None => tax.ledger_name.clone(),
        };
        lines.push(format!("  {label:<55} {:>14}", tax.amount));
    }
    lines.push(format!(
        "  {:<55} {:>14}",
        "Grand total", invoice.grand_total
    ));
    lines.join("\n")
}

fn payment_line(p: &ot_store::payments::Payment) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        p.name.as_deref().unwrap_or_default(),
        p.date,
        p.party_name,
        p.amount,
        p.status
    )
}

fn payment_detail(p: &ot_store::payments::Payment) -> String {
    let mut lines = vec![
        format!(
            "{} {} {}",
            p.name.as_deref().unwrap_or("(preview)"),
            p.date,
            p.status
        ),
        format!(
            "{} {} via {} ({})",
            if p.payment_type == ot_store::payments::PaymentType::Pay {
                "Paid to"
            } else {
                "Received from"
            },
            p.party_name,
            p.payment_method_name,
            p.payment_ledger_name
        ),
        format!("Amount\t{}", p.amount),
    ];
    if p.writeoff != "0.00" && !p.writeoff.trim_start_matches(['0', '.']).is_empty() {
        lines.push(format!("Write-off\t{}", p.writeoff));
    }
    for a in &p.allocations {
        lines.push(format!("  {}\t{}", a.invoice_name, a.amount));
    }
    for t in &p.taxes {
        lines.push(format!(
            "  Tax {} -> {}\t{}",
            t.from_ledger_name, t.ledger_name, t.amount
        ));
    }
    lines.join("\n")
}

fn read_payment_input(
    input: &mut dyn BufRead,
) -> Result<ot_store::payments::PaymentInput, CliError> {
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    serde_json::from_str(&text).map_err(|e| {
        CliError::new(
            ExitCode::Invalid,
            format!("Give the payment as JSON on standard input: {e}"),
        )
    })
}

fn find_payment(store: &Store, name: &str) -> Result<ot_store::payments::Payment, CliError> {
    let filter = ot_store::payments::PaymentFilter {
        q: Some(name.trim().to_owned()),
        ..Default::default()
    };
    store
        .payments(&filter)?
        .into_iter()
        .find(|p| {
            p.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(name.trim()))
        })
        .ok_or_else(|| {
            CliError::new(
                ExitCode::Missing,
                format!("There is no payment {}.", name.trim()),
            )
        })
}

fn payment_command(
    path: &Path,
    command: &PaymentCommand,
    input: &mut dyn BufRead,
) -> Result<Output, CliError> {
    use ot_store::payments::PaymentAction;
    const ACTOR: &str = "Command line";
    match command {
        PaymentCommand::List => {
            let rows = open_existing(path)?.payments(&Default::default())?;
            let text = rows.iter().map(payment_line).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        PaymentCommand::Show { name } => {
            let store = open_existing(path)?;
            let found = find_payment(&store, name)?;
            let payment = store.payment(found.id.unwrap_or_default())?;
            Ok(Output::new(payment_detail(&payment), &payment))
        }
        PaymentCommand::Preview => {
            let payment_input = read_payment_input(input)?;
            let payment = open_existing(path)?.preview_payment(&payment_input)?;
            Ok(Output::new(payment_detail(&payment), &payment))
        }
        PaymentCommand::Draft => {
            let payment_input = read_payment_input(input)?;
            let payment = open_existing(path)?.add_payment(payment_input)?;
            Ok(Output::new(
                format!(
                    "Saved draft {}.",
                    payment.name.as_deref().unwrap_or_default()
                ),
                &payment,
            ))
        }
        PaymentCommand::Submit { name } => {
            let mut store = open_existing(path)?;
            let found = find_payment(&store, name)?;
            let payment = store.submit_payment(
                found.id.unwrap_or_default(),
                &PaymentAction {
                    revision: found.revision,
                    reason: None,
                },
                ACTOR,
            )?;
            let settled = payment
                .allocations
                .iter()
                .map(|a| a.invoice_name.clone())
                .collect::<Vec<_>>()
                .join(", ");
            Ok(Output::new(
                if settled.is_empty() {
                    format!("Submitted {}.", payment.name.as_deref().unwrap_or_default())
                } else {
                    format!(
                        "Submitted {}, settling {settled}.",
                        payment.name.as_deref().unwrap_or_default()
                    )
                },
                &payment,
            ))
        }
        PaymentCommand::Cancel { name, reason } => {
            let mut store = open_existing(path)?;
            let found = find_payment(&store, name)?;
            let payment = store.cancel_payment(
                found.id.unwrap_or_default(),
                &PaymentAction {
                    revision: found.revision,
                    reason: Some(reason.clone()),
                },
                ACTOR,
            )?;
            Ok(Output::new(
                format!(
                    "Cancelled {}; its invoices owe the amounts again.",
                    payment.name.as_deref().unwrap_or_default()
                ),
                &payment,
            ))
        }
    }
}

fn read_invoice_input(
    input: &mut dyn BufRead,
) -> Result<ot_store::invoices::InvoiceInput, CliError> {
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    serde_json::from_str(&text).map_err(|e| {
        CliError::new(
            ExitCode::Invalid,
            format!("Give the invoice as JSON on standard input: {e}"),
        )
    })
}

fn find_invoice(
    store: &Store,
    kind: ot_store::invoices::InvoiceKind,
    name: &str,
) -> Result<ot_store::invoices::Invoice, CliError> {
    let filter = ot_store::invoices::InvoiceFilter {
        q: Some(name.trim().to_owned()),
        ..Default::default()
    };
    store
        .invoices(kind, &filter)?
        .into_iter()
        .find(|i| {
            i.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(name.trim()))
        })
        .ok_or_else(|| {
            CliError::new(
                ExitCode::Missing,
                format!("No {} named {name}.", kind.label().to_lowercase()),
            )
        })
}

fn invoice_command(
    path: &Path,
    command: &InvoiceCommand,
    input: &mut dyn BufRead,
) -> Result<Output, CliError> {
    const ACTOR: &str = "Command line";
    match command {
        InvoiceCommand::List { purchase } => {
            let rows =
                open_existing(path)?.invoices(invoice_kind(*purchase), &Default::default())?;
            let text = rows.iter().map(invoice_line).collect::<Vec<_>>().join("\n");
            Ok(Output::new(text, &rows))
        }
        InvoiceCommand::Show { name, purchase } => {
            let store = open_existing(path)?;
            let found = find_invoice(&store, invoice_kind(*purchase), name)?;
            let invoice = store.invoice(found.kind, found.id.unwrap_or_default())?;
            Ok(Output::new(invoice_detail(&invoice), &invoice))
        }
        InvoiceCommand::Preview { purchase } => {
            let invoice_input = read_invoice_input(input)?;
            let invoice =
                open_existing(path)?.preview_invoice(invoice_kind(*purchase), &invoice_input)?;
            Ok(Output::new(invoice_detail(&invoice), &invoice))
        }
        InvoiceCommand::Draft { purchase } => {
            let invoice_input = read_invoice_input(input)?;
            let invoice =
                open_existing(path)?.add_invoice(invoice_kind(*purchase), invoice_input)?;
            Ok(Output::new(
                format!(
                    "Saved draft {}.",
                    invoice.name.as_deref().unwrap_or_default()
                ),
                &invoice,
            ))
        }
        InvoiceCommand::Submit { name, purchase } => {
            let mut store = open_existing(path)?;
            let found = find_invoice(&store, invoice_kind(*purchase), name)?;
            let invoice = store.submit_invoice(
                found.kind,
                found.id.unwrap_or_default(),
                &ot_store::invoices::InvoiceAction {
                    revision: found.revision,
                    reason: None,
                },
                ACTOR,
            )?;
            Ok(Output::new(
                format!(
                    "Submitted {}: {} {} is now {}.",
                    invoice.name.as_deref().unwrap_or_default(),
                    invoice.currency,
                    invoice.grand_total,
                    invoice.status
                ),
                &invoice,
            ))
        }
        InvoiceCommand::Return {
            name,
            date,
            purchase,
        } => {
            let mut store = open_existing(path)?;
            let found = find_invoice(&store, invoice_kind(*purchase), name)?;
            let date = date
                .clone()
                .unwrap_or_else(|| ot_core::setup::today_utc().to_string());
            let draft = store.draft_return(
                found.kind,
                found.id.unwrap_or_default(),
                &ot_store::invoices::ReturnRequest { date, series: None },
            )?;
            Ok(Output::new(
                format!(
                    "Saved draft return {} against {}: {} {}.",
                    draft.name.as_deref().unwrap_or_default(),
                    found.name.as_deref().unwrap_or_default(),
                    draft.currency,
                    draft.grand_total
                ),
                &draft,
            ))
        }
        InvoiceCommand::Cancel {
            name,
            reason,
            purchase,
        } => {
            let mut store = open_existing(path)?;
            let found = find_invoice(&store, invoice_kind(*purchase), name)?;
            let invoice = store.cancel_invoice(
                found.kind,
                found.id.unwrap_or_default(),
                &ot_store::invoices::InvoiceAction {
                    revision: found.revision,
                    reason: Some(reason.clone()),
                },
                ACTOR,
            )?;
            Ok(Output::new(
                format!(
                    "Cancelled {} and its ledger entries.",
                    invoice.name.as_deref().unwrap_or_default()
                ),
                &invoice,
            ))
        }
    }
}

fn read_password(input: &mut dyn BufRead, prompt: &str) -> Result<String, CliError> {
    if std::io::stdin().is_terminal() {
        eprint!("{prompt} (it will show as you type): ");
        let _ = std::io::stderr().flush();
    }
    let mut line = String::new();
    input.read_line(&mut line)?;
    let password = line.trim_end_matches(['\r', '\n']).to_owned();
    if password.is_empty() {
        return Err(CliError::new(
            ExitCode::Invalid,
            "Give the password on standard input, e.g. `printf '%s\\n' \"$PASSWORD\" | opentally user add ...`.",
        ));
    }
    Ok(password)
}

fn find_user(store: &Store, username: &str) -> Result<UserInfo, CliError> {
    store
        .credentials(username)?
        .map(|(user, _)| user)
        .ok_or_else(|| CliError::new(ExitCode::Missing, format!("There is no user {username}.")))
}

fn roles_text(roles: &[Role]) -> String {
    roles.iter().map(|r| r.key()).collect::<Vec<_>>().join(", ")
}

fn run_user(
    path: &Path,
    command: &UserCommand,
    input: &mut dyn BufRead,
) -> Result<Output, CliError> {
    match command {
        UserCommand::Add(args) => {
            let password = read_password(input, "Password")?;
            let username = args.username.trim().to_owned();
            if !ot_core::auth::valid_username(&username) {
                return Err(CliError::new(
                    ExitCode::Invalid,
                    "Use 1 to 64 letters, digits, dots, hyphens, underscores or @ for the user name.",
                ));
            }
            let record = NewUserRecord {
                username,
                full_name: args.full_name.trim().to_owned(),
                password_hash: auth::hash_password(&password)?,
                roles: args.roles.clone(),
            };
            let mut store = open_existing(path)?;
            let user = store.create_user(record)?;
            Ok(Output::new(
                format!(
                    "Added {} ({}) with roles {}.",
                    user.username,
                    user.full_name,
                    roles_text(&user.roles)
                ),
                &user,
            ))
        }
        UserCommand::List => {
            let store = open_existing(path)?;
            let users = store.users()?;
            let mut text = format!("{:<20} {:<28} {:<8} ROLES", "USER", "NAME", "ENABLED");
            for user in &users {
                text.push_str(&format!(
                    "\n{:<20} {:<28} {:<8} {}",
                    user.username,
                    user.full_name,
                    if user.enabled { "yes" } else { "no" },
                    roles_text(&user.roles)
                ));
            }
            if users.is_empty() {
                text = "The book has no users yet.".into();
            }
            Ok(Output::new(text, &users))
        }
        UserCommand::Set(args) => {
            let password_hash = if args.password {
                Some(auth::hash_password(&read_password(input, "New password")?)?)
            } else {
                None
            };
            let update = UserUpdate {
                full_name: args.full_name.as_ref().map(|n| n.trim().to_owned()),
                enabled: if args.enable {
                    Some(true)
                } else if args.disable {
                    Some(false)
                } else {
                    None
                },
                roles: (!args.roles.is_empty()).then(|| args.roles.clone()),
                password_hash,
            };
            let mut store = open_existing(path)?;
            let user = find_user(&store, &args.username)?;
            let user = store.update_user(user.id, update)?;
            Ok(Output::new(
                format!(
                    "Updated {}: {}, roles {}.",
                    user.username,
                    if user.enabled { "enabled" } else { "disabled" },
                    roles_text(&user.roles)
                ),
                &user,
            ))
        }
    }
}

fn run_token(path: &Path, command: &TokenCommand) -> Result<Output, CliError> {
    match command {
        TokenCommand::Create { user, name, scope } => {
            let mut store = open_existing(path)?;
            let owner = find_user(&store, user)?;
            if *scope == Scope::Admin && !owner.roles.contains(&Role::SystemManager) {
                return Err(CliError::new(
                    ExitCode::Invalid,
                    "Only a System Manager can have an admin token.",
                ));
            }
            let secret = format!("{}{}", auth::TOKEN_PREFIX, auth::random_hex(32)?);
            let info = store.create_token(owner.id, name, &auth::token_hash(&secret), *scope)?;
            let mut value = serde_json::to_value(&info).unwrap_or(Value::Null);
            value["secret"] = Value::String(secret.clone());
            Ok(Output {
                text: format!(
                    "Created token {} \"{}\" for {} with scope {}.\n{secret}\nKeep this secret safe; it is not shown again.",
                    info.id,
                    info.name,
                    info.username,
                    info.scope.key()
                ),
                value,
            })
        }
        TokenCommand::List { user } => {
            let store = open_existing(path)?;
            let owner = user.as_deref().map(|u| find_user(&store, u)).transpose()?;
            let tokens = store.tokens(owner.map(|u| u.id))?;
            let mut text = format!(
                "{:<5} {:<16} {:<24} {:<7} STATE",
                "ID", "USER", "NAME", "SCOPE"
            );
            for token in &tokens {
                text.push_str(&format!(
                    "\n{:<5} {:<16} {:<24} {:<7} {}",
                    token.id,
                    token.username,
                    token.name,
                    token.scope.key(),
                    if token.revoked { "revoked" } else { "active" }
                ));
            }
            if tokens.is_empty() {
                text = "There are no tokens.".into();
            }
            Ok(Output::new(text, &tokens))
        }
        TokenCommand::Revoke { id } => {
            let mut store = open_existing(path)?;
            let token = store.revoke_token(*id, None)?;
            Ok(Output::new(
                format!("Revoked token {} \"{}\".", token.id, token.name),
                &token,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn cli(dir: &Path, args: &[&str]) -> Cli {
        let book = dir.join("book.duckdb");
        let mut all = vec!["opentally", "--db", book.to_str().unwrap()];
        all.extend_from_slice(args);
        Cli::parse_from(all)
    }

    fn exec(dir: &Path, args: &[&str], stdin: &str) -> Result<Output, CliError> {
        let cli = cli(dir, args);
        let command = cli.command.as_ref().unwrap();
        run(&cli, command, &mut Cursor::new(stdin.as_bytes().to_vec()))
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ot-cli-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn migrate_creates_then_reports_up_to_date() {
        let dir = temp("migrate");
        let created = exec(&dir, &["migrate"], "").unwrap();
        assert!(
            created.text.starts_with("Created a new book"),
            "{}",
            created.text
        );
        let again = exec(&dir, &["--json", "migrate"], "").unwrap();
        assert_eq!(again.value["from_version"], again.value["to_version"]);
        let info = exec(&dir, &["info"], "").unwrap();
        assert!(info.text.contains("Users: 0"), "{}", info.text);
    }

    #[test]
    fn missing_book_and_bad_input_have_their_own_exit_codes() {
        let dir = temp("codes");
        assert_eq!(
            exec(&dir, &["info"], "").unwrap_err().code,
            ExitCode::Missing
        );
        exec(&dir, &["migrate"], "").unwrap();
        let no_password = exec(
            &dir,
            &[
                "user",
                "add",
                "asha",
                "--name",
                "Asha",
                "--role",
                "system_manager",
            ],
            "",
        );
        assert_eq!(no_password.unwrap_err().code, ExitCode::Invalid);
        let short = exec(
            &dir,
            &[
                "user",
                "add",
                "asha",
                "--name",
                "Asha",
                "--role",
                "system_manager",
            ],
            "short\n",
        );
        assert_eq!(short.unwrap_err().code, ExitCode::Invalid);
        assert!(
            Cli::try_parse_from([
                "opentally",
                "user",
                "add",
                "x",
                "--name",
                "X",
                "--role",
                "boss"
            ])
            .is_err()
        );
        let error = CliError::new(ExitCode::Conflict, "taken");
        assert_eq!(error.render(true), r#"{"code":4,"error":"taken"}"#);
    }

    #[test]
    fn users_and_tokens_round_trip() {
        let dir = temp("users");
        exec(&dir, &["migrate"], "").unwrap();
        let added = exec(
            &dir,
            &[
                "--json",
                "user",
                "add",
                "asha",
                "--name",
                "Asha Patel",
                "--role",
                "system_manager",
            ],
            "correct horse battery\n",
        )
        .unwrap();
        assert_eq!(added.value["roles"], json!(["system_manager"]));
        let duplicate = exec(
            &dir,
            &["user", "add", "asha", "--name", "A", "--role", "viewer"],
            "correct horse battery\n",
        );
        assert_eq!(duplicate.unwrap_err().code, ExitCode::Conflict);
        exec(
            &dir,
            &[
                "user",
                "add",
                "ravi",
                "--name",
                "Ravi",
                "--role",
                "books_user",
            ],
            "another long secret\n",
        )
        .unwrap();
        let list = exec(&dir, &["user", "list"], "").unwrap();
        assert!(
            list.text.contains("asha") && list.text.contains("books_user"),
            "{}",
            list.text
        );

        // The last System Manager cannot be disabled.
        let disable = exec(&dir, &["user", "set", "asha", "--disable"], "");
        assert_eq!(disable.unwrap_err().code, ExitCode::Conflict);
        let renamed = exec(
            &dir,
            &[
                "user",
                "set",
                "ravi",
                "--name",
                "Ravi Shah",
                "--role",
                "viewer",
            ],
            "",
        )
        .unwrap();
        assert!(renamed.text.contains("viewer"));

        let admin_for_viewer = exec(
            &dir,
            &[
                "token", "create", "--user", "ravi", "--name", "X", "--scope", "admin",
            ],
            "",
        );
        assert_eq!(admin_for_viewer.unwrap_err().code, ExitCode::Invalid);
        let token = exec(
            &dir,
            &[
                "--json", "token", "create", "--user", "asha", "--name", "Claude", "--scope",
                "draft",
            ],
            "",
        )
        .unwrap();
        let secret = token.value["secret"].as_str().unwrap().to_owned();
        assert!(secret.starts_with("ot_") && secret.len() == 67);
        let store = Store::open(&dir.join("book.duckdb")).unwrap();
        let (user, scope) = store.token(&auth::token_hash(&secret)).unwrap().unwrap();
        assert_eq!((user.username.as_str(), scope), ("asha", Scope::Draft));
        drop(store);
        let id = token.value["id"].as_i64().unwrap().to_string();
        assert!(
            exec(&dir, &["token", "revoke", &id], "")
                .unwrap()
                .text
                .starts_with("Revoked")
        );
        let tokens = exec(&dir, &["--json", "token", "list", "--user", "asha"], "").unwrap();
        assert_eq!(tokens.value[0]["revoked"], true);
    }

    #[test]
    fn backup_and_restore_keep_the_previous_book() {
        let dir = temp("backup");
        exec(&dir, &["migrate"], "").unwrap();
        exec(
            &dir,
            &[
                "user",
                "add",
                "asha",
                "--name",
                "Asha",
                "--role",
                "system_manager",
            ],
            "correct horse battery\n",
        )
        .unwrap();
        let copy = dir.join("copy.duckdb");
        exec(&dir, &["backup", copy.to_str().unwrap()], "").unwrap();
        let again = exec(&dir, &["backup", copy.to_str().unwrap()], "");
        assert_eq!(again.unwrap_err().code, ExitCode::Conflict);

        // A change after the backup is undone by restoring it.
        exec(
            &dir,
            &["user", "add", "ravi", "--name", "Ravi", "--role", "viewer"],
            "another long secret\n",
        )
        .unwrap();
        let unconfirmed = exec(&dir, &["restore", copy.to_str().unwrap()], "");
        assert_eq!(unconfirmed.unwrap_err().code, ExitCode::Invalid);
        let restored = exec(&dir, &["restore", copy.to_str().unwrap(), "--yes"], "").unwrap();
        assert!(
            restored.text.contains("before-restore"),
            "{}",
            restored.text
        );
        let users = exec(&dir, &["--json", "user", "list"], "").unwrap();
        assert_eq!(users.value.as_array().unwrap().len(), 1);
        assert!(dir.join("book.duckdb.before-restore").exists());

        let not_a_book = dir.join("notes.txt");
        fs::write(&not_a_book, "hello").unwrap();
        assert!(
            exec(
                &dir,
                &["restore", not_a_book.to_str().unwrap(), "--yes"],
                ""
            )
            .is_err()
        );
    }

    #[test]
    fn chart_templates_are_listed_and_applied() {
        let dir = temp("chart");
        exec(&dir, &["migrate"], "").unwrap();
        let list = exec(&dir, &["--json", "chart", "list"], "").unwrap();
        assert_eq!(list.value.as_array().unwrap().len(), 14);
        let applied = exec(
            &dir,
            &["chart", "apply", "Tally (India) - Reserved Groups"],
            "",
        )
        .unwrap();
        assert!(applied.text.contains("28 groups"), "{}", applied.text);
        let unknown = exec(&dir, &["chart", "apply", "Atlantis"], "");
        assert_eq!(unknown.unwrap_err().code, ExitCode::Invalid);
    }

    #[test]
    fn number_series_are_managed_from_the_command_line() {
        let dir = temp("series");
        exec(&dir, &["migrate"], "").unwrap();
        let list = exec(&dir, &["--json", "series", "list"], "").unwrap();
        assert_eq!(list.value.as_array().unwrap().len(), 9);
        let added = exec(
            &dir,
            &[
                "series",
                "add",
                "GST-26-",
                "--type",
                "sales_invoice",
                "--start",
                "1",
                "--pad",
                "3",
                "--default",
            ],
            "",
        )
        .unwrap();
        assert!(added.text.contains("next GST-26-001"), "{}", added.text);
        assert!(added.text.contains("(default)"), "{}", added.text);
        let set = exec(&dir, &["series", "set", "GST-26-", "--start", "50"], "").unwrap();
        assert!(set.text.contains("next GST-26-050"), "{}", set.text);
        exec(&dir, &["series", "delete", "SINV-"], "").unwrap();
        let missing = exec(&dir, &["series", "delete", "SINV-"], "");
        assert_eq!(missing.unwrap_err().code, ExitCode::Missing);
        let unknown = exec(&dir, &["series", "add", "X-", "--type", "invoice"], "");
        assert_eq!(unknown.unwrap_err().code, ExitCode::Invalid);
    }

    #[test]
    fn parties_are_managed_from_the_command_line() {
        let dir = temp("parties");
        exec(&dir, &["migrate"], "").unwrap();
        let added = exec(
            &dir,
            &[
                "--json",
                "party",
                "add",
                "Asha Stores",
                "--role",
                "customer",
                "--gstin",
                "24aapfu0939f1zv",
            ],
            "",
        )
        .unwrap();
        assert_eq!(added.value["gstin"], "24AAPFU0939F1ZV");
        let id = added.value["id"].as_i64().unwrap();
        exec(
            &dir,
            &["party", "add", "Kiran Mills", "--role", "supplier"],
            "",
        )
        .unwrap();
        let customers = exec(&dir, &["--json", "party", "list", "--role", "customer"], "").unwrap();
        assert_eq!(customers.value.as_array().unwrap().len(), 1);
        let bad = exec(&dir, &["party", "add", "X", "--gstin", "invalid"], "");
        assert_eq!(bad.unwrap_err().code, ExitCode::Invalid);
        let role = exec(&dir, &["party", "add", "Y", "--role", "vendor"], "");
        assert_eq!(role.unwrap_err().code, ExitCode::Invalid);
        let duplicate = exec(&dir, &["party", "add", "asha stores"], "");
        assert_eq!(duplicate.unwrap_err().code, ExitCode::Conflict);
        exec(&dir, &["party", "delete", &id.to_string()], "").unwrap();
        let gone = exec(&dir, &["party", "delete", &id.to_string()], "");
        assert_eq!(gone.unwrap_err().code, ExitCode::Missing);
    }

    #[test]
    fn returns_from_the_command_line() {
        let dir = temp("returns");
        exec(&dir, &["migrate"], "").unwrap();
        let book = dir.join("book.duckdb");
        let (party, item) = {
            let mut store = Store::open(&book).unwrap();
            let setup: ot_store::chart::CompanySetup = serde_json::from_value(json!({
                "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
            }))
            .unwrap();
            store
                .setup_company(setup, ot_core::setup::today_utc())
                .unwrap();
            store
                .update_accounting_settings(ot_store::chart::SettingsUpdate {
                    enable_invoice_returns: Some(true),
                    ..Default::default()
                })
                .unwrap();
            let party = store
                .add_party(
                    serde_json::from_value(json!({"name": "Asha Stores", "role": "customer"}))
                        .unwrap(),
                )
                .unwrap();
            let item = store
                .add_item(
                    serde_json::from_value(json!({"name": "Basmati Rice", "rate": "125.50"}))
                        .unwrap(),
                )
                .unwrap();
            (party.id, item.id)
        };
        let today = ot_core::setup::today_utc().to_string();
        let body = json!({"party_id": party, "date": today, "items": [{"item_id": item, "quantity": "2"}]});
        exec(&dir, &["invoice", "draft"], &body.to_string()).unwrap();
        let early = exec(&dir, &["invoice", "return", "SINV-1001"], "");
        assert_eq!(early.unwrap_err().code, ExitCode::Invalid);
        exec(&dir, &["invoice", "submit", "SINV-1001"], "").unwrap();
        let drafted = exec(&dir, &["invoice", "return", "sinv-1001"], "").unwrap();
        assert_eq!(
            drafted.text,
            "Saved draft return SINV-1002 against SINV-1001: INR -251.00."
        );
        exec(&dir, &["invoice", "submit", "SINV-1002"], "").unwrap();
        let list = exec(&dir, &["invoice", "list"], "").unwrap();
        assert!(list.text.contains("Return Issued"), "{}", list.text);
    }

    #[test]
    fn payments_from_the_command_line() {
        let dir = temp("payments");
        exec(&dir, &["migrate"], "").unwrap();
        let book = dir.join("book.duckdb");
        let (party, item, cash) = {
            let mut store = Store::open(&book).unwrap();
            let setup: ot_store::chart::CompanySetup = serde_json::from_value(json!({
                "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
            }))
            .unwrap();
            store
                .setup_company(setup, ot_core::setup::today_utc())
                .unwrap();
            let party = store
                .add_party(
                    serde_json::from_value(json!({"name": "Asha Stores", "role": "customer"}))
                        .unwrap(),
                )
                .unwrap();
            let item = store
                .add_item(
                    serde_json::from_value(json!({"name": "Basmati Rice", "rate": "125.50"}))
                        .unwrap(),
                )
                .unwrap();
            let cash = store
                .payment_methods()
                .unwrap()
                .into_iter()
                .find(|m| m.name == "Cash")
                .unwrap()
                .id;
            (party.id, item.id, cash)
        };
        let today = ot_core::setup::today_utc().to_string();
        let body = json!({"party_id": party, "date": today, "items": [{"item_id": item, "quantity": "2"}]});
        exec(&dir, &["invoice", "draft"], &body.to_string()).unwrap();
        exec(&dir, &["invoice", "submit", "SINV-1001"], "").unwrap();
        let invoice_id = Store::open(&book)
            .unwrap()
            .invoices(ot_store::invoices::InvoiceKind::Sales, &Default::default())
            .unwrap()[0]
            .id
            .unwrap();
        let payment = json!({"date": today, "payment_method_id": cash,
            "allocations": [{"invoice_id": invoice_id}]})
        .to_string();
        let preview = exec(&dir, &["payment", "preview"], &payment).unwrap();
        assert!(
            preview.text.contains("Received from Asha Stores via Cash"),
            "{}",
            preview.text
        );
        assert!(preview.text.contains("251.00"), "{}", preview.text);
        let draft = exec(&dir, &["payment", "draft"], &payment).unwrap();
        assert_eq!(draft.text, "Saved draft PAY-1001.");
        let submitted = exec(&dir, &["payment", "submit", "pay-1001"], "").unwrap();
        assert_eq!(submitted.text, "Submitted PAY-1001, settling SINV-1001.");
        let invoices = exec(&dir, &["invoice", "list"], "").unwrap();
        assert!(invoices.text.contains("Paid"), "{}", invoices.text);
        let missing = exec(&dir, &["payment", "show", "PAY-9999"], "");
        assert_eq!(missing.unwrap_err().code, ExitCode::Missing);
        let cancelled = exec(
            &dir,
            &[
                "payment",
                "cancel",
                "PAY-1001",
                "--reason",
                "Cheque bounced",
            ],
            "",
        )
        .unwrap();
        assert_eq!(
            cancelled.text,
            "Cancelled PAY-1001; its invoices owe the amounts again."
        );
        let invoices = exec(&dir, &["invoice", "list"], "").unwrap();
        assert!(invoices.text.contains("Unpaid"), "{}", invoices.text);
    }

    #[test]
    fn invoices_from_the_command_line() {
        let dir = temp("invoices");
        exec(&dir, &["migrate"], "").unwrap();
        let book = dir.join("book.duckdb");
        let (party, item) = {
            let mut store = Store::open(&book).unwrap();
            let setup: ot_store::chart::CompanySetup = serde_json::from_value(json!({
                "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
            }))
            .unwrap();
            store
                .setup_company(setup, ot_core::setup::today_utc())
                .unwrap();
            let party = store
                .add_party(
                    serde_json::from_value(json!({"name": "Asha Stores", "role": "customer"}))
                        .unwrap(),
                )
                .unwrap();
            let item = store
                .add_item(
                    serde_json::from_value(json!({"name": "Basmati Rice", "rate": "125.50"}))
                        .unwrap(),
                )
                .unwrap();
            (party.id, item.id)
        };
        let body = json!({
            "party_id": party, "date": ot_core::setup::today_utc().to_string(),
            "items": [{"item_id": item, "quantity": "2"}]
        })
        .to_string();
        let preview = exec(&dir, &["invoice", "preview"], &body).unwrap();
        assert!(preview.text.contains("Grand total"), "{}", preview.text);
        assert!(preview.text.contains("251.00"), "{}", preview.text);
        let draft = exec(&dir, &["invoice", "draft"], &body).unwrap();
        assert_eq!(draft.text, "Saved draft SINV-1001.");
        let bad = exec(&dir, &["invoice", "draft"], "not json");
        assert_eq!(bad.unwrap_err().code, ExitCode::Invalid);
        let submitted = exec(&dir, &["invoice", "submit", "sinv-1001"], "").unwrap();
        assert_eq!(
            submitted.text,
            "Submitted SINV-1001: INR 251.00 is now Unpaid."
        );
        let again = exec(&dir, &["invoice", "submit", "SINV-1001"], "");
        assert_eq!(again.unwrap_err().code, ExitCode::Conflict);
        let missing = exec(&dir, &["invoice", "show", "SINV-9999"], "");
        assert_eq!(missing.unwrap_err().code, ExitCode::Missing);
        let cancelled = exec(
            &dir,
            &[
                "invoice",
                "cancel",
                "SINV-1001",
                "--reason",
                "Wrong customer",
            ],
            "",
        )
        .unwrap();
        assert_eq!(
            cancelled.text,
            "Cancelled SINV-1001 and its ledger entries."
        );
        let list = exec(&dir, &["invoice", "list"], "").unwrap();
        assert!(list.text.contains("Cancelled"), "{}", list.text);
        let purchases = exec(&dir, &["invoice", "list", "--purchase"], "").unwrap();
        assert_eq!(purchases.text, "");
    }

    #[test]
    fn items_and_units_are_managed_from_the_command_line() {
        let dir = temp("items");
        exec(&dir, &["migrate"], "").unwrap();
        // A book whose company is not set up has no Sales ledger to default to.
        let no_account = exec(&dir, &["item", "add", "Rice"], "");
        assert_eq!(no_account.unwrap_err().code, ExitCode::Invalid);
        let book = dir.join("book.duckdb");
        {
            let mut store = Store::open(&book).unwrap();
            let setup: ot_store::chart::CompanySetup = serde_json::from_value(json!({
                "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank"
            }))
            .unwrap();
            store
                .setup_company(setup, ot_core::setup::today_utc())
                .unwrap();
        }
        exec(&dir, &["unit", "add", "Bag", "--whole"], "").unwrap();
        let units = exec(&dir, &["--json", "unit", "list"], "").unwrap();
        assert_eq!(units.value.as_array().unwrap().len(), 7);
        let added = exec(
            &dir,
            &[
                "--json",
                "item",
                "add",
                "Basmati Rice",
                "--unit",
                "Kg",
                "--rate",
                "125.5",
                "--hsn",
                "1006",
            ],
            "",
        )
        .unwrap();
        assert_eq!(added.value["rate"], "125.50");
        let id = added.value["id"].as_i64().unwrap().to_string();
        let found = exec(&dir, &["--json", "item", "list", "--search", "rice"], "").unwrap();
        assert_eq!(found.value.as_array().unwrap().len(), 1);
        let bad = exec(&dir, &["item", "add", "Dal", "--hsn", "12A4"], "");
        assert_eq!(bad.unwrap_err().code, ExitCode::Invalid);
        let kind = exec(&dir, &["item", "add", "Dal", "--type", "good"], "");
        assert_eq!(kind.unwrap_err().code, ExitCode::Invalid);
        exec(&dir, &["item", "delete", &id], "").unwrap();
    }

    #[test]
    fn gst_taxes_are_added_and_listed_from_the_command_line() {
        let dir = temp("taxes");
        exec(&dir, &["migrate"], "").unwrap();
        let empty = exec(&dir, &["--json", "tax", "list"], "").unwrap();
        assert!(empty.value.as_array().unwrap().is_empty());
        let added = exec(&dir, &["tax", "add-gst"], "").unwrap();
        assert!(
            added.text.starts_with("Added 18 GST taxes"),
            "{}",
            added.text
        );
        let again = exec(&dir, &["tax", "add-gst"], "").unwrap();
        assert!(
            again.text.starts_with("Added 0 GST taxes"),
            "{}",
            again.text
        );
        let list = exec(&dir, &["tax", "list"], "").unwrap();
        assert!(
            list.text
                .contains("GST-18               18%  CGST 9% + SGST 9%"),
            "{}",
            list.text
        );
    }

    #[test]
    fn rates_and_payment_methods_from_the_command_line() {
        let dir = temp("rates");
        exec(&dir, &["migrate"], "").unwrap();
        let set = exec(
            &dir,
            &["rate", "set", "usd", "inr", "83.25", "--date", "2026-04-01"],
            "",
        )
        .unwrap();
        assert_eq!(set.text, "Recorded 1 USD = 83.25 INR on 2026-04-01.");
        let get = exec(
            &dir,
            &["rate", "get", "INR", "USD", "--date", "2026-04-02"],
            "",
        )
        .unwrap();
        assert!(get.text.contains("from the opposite pair"), "{}", get.text);
        let missing = exec(
            &dir,
            &["rate", "get", "EUR", "INR", "--date", "2026-04-02"],
            "",
        );
        assert_eq!(missing.unwrap_err().code, ExitCode::Missing);
        let bad = exec(&dir, &["rate", "set", "USD", "INR", "0"], "");
        assert_eq!(bad.unwrap_err().code, ExitCode::Invalid);
        let list = exec(&dir, &["--json", "rate", "list"], "").unwrap();
        assert_eq!(list.value.as_array().unwrap().len(), 1);
        let methods = exec(&dir, &["payment-method", "list"], "").unwrap();
        assert!(
            methods.text.contains("Cash") && methods.text.contains("Bank"),
            "{}",
            methods.text
        );
    }

    #[test]
    fn fiscal_years_and_periods_from_the_command_line() {
        let dir = temp("periods");
        exec(&dir, &["migrate"], "").unwrap();
        {
            let mut store = Store::open(&dir.join("book.duckdb")).unwrap();
            let setup: ot_store::chart::CompanySetup = serde_json::from_value(json!({
                "company_name": "Shree Traders", "country": "India", "bank_name": "HDFC Bank",
                "fiscal_year_start": "2024-04-01"
            }))
            .unwrap();
            store
                .setup_company(setup, ot_core::setup::today_utc())
                .unwrap();
        }
        let years = exec(&dir, &["fiscal-year", "list"], "").unwrap();
        assert!(years.text.starts_with("2024-2025"), "{}", years.text);
        let next = exec(&dir, &["fiscal-year", "next"], "").unwrap();
        assert!(next.text.contains("2025-2026"), "{}", next.text);
        let months = exec(&dir, &["period", "months", "2024-2025"], "").unwrap();
        assert!(
            months.text.starts_with("Added 12 monthly periods"),
            "{}",
            months.text
        );
        let closed = exec(&dir, &["period", "close", "apr 2024"], "").unwrap();
        assert!(closed.text.contains("(closed)"), "{}", closed.text);
        exec(&dir, &["period", "reopen", "Apr 2024"], "").unwrap();
        let missing = exec(&dir, &["period", "close", "Apr 1999"], "");
        assert_eq!(missing.unwrap_err().code, ExitCode::Missing);
    }

    #[test]
    fn cost_centres_dimensions_and_terms_from_the_command_line() {
        let dir = temp("centres");
        exec(&dir, &["migrate"], "").unwrap();
        exec(&dir, &["cost-centre", "add", "Branches", "--group"], "").unwrap();
        exec(
            &dir,
            &["cost-centre", "add", "Surat", "--under", "branches"],
            "",
        )
        .unwrap();
        let tree = exec(&dir, &["cost-centre", "list"], "").unwrap();
        assert_eq!(tree.text, "Local book/\n  Branches/\n    Surat");
        let leaf = exec(
            &dir,
            &["cost-centre", "add", "Counter", "--under", "Surat"],
            "",
        );
        assert_eq!(leaf.unwrap_err().code, ExitCode::Invalid);
        exec(&dir, &["dimension", "add", "Project"], "").unwrap();
        exec(&dir, &["dimension", "add-value", "project", "Fit-out"], "").unwrap();
        let dims = exec(&dir, &["dimension", "list"], "").unwrap();
        assert_eq!(dims.text, "Project: Fit-out");
        let terms = exec(&dir, &["terms", "list"], "").unwrap();
        assert!(
            terms.text.contains("Net 30               100% in 30 days"),
            "{}",
            terms.text
        );
        let plan = exec(
            &dir,
            &["terms", "schedule", "net 30", "500", "--date", "2026-04-10"],
            "",
        )
        .unwrap();
        assert_eq!(plan.text, "2026-05-10          500.00  (100%)");
    }

    #[test]
    fn a_book_in_use_is_reported_clearly() {
        let dir = temp("locked");
        exec(&dir, &["migrate"], "").unwrap();
        // DuckDB locks the file per process; another process holding it reports this text.
        let error = database_error(
            "IO Error: Could not set lock on file \"book.duckdb\": Conflicting lock is held",
        );
        assert_eq!(error.code, ExitCode::BookInUse);
    }
}
