//! Payment terms (roadmap step 1.9d): when invoices fall due.

use leptos::{prelude::*, task::spawn_local};
use ot_api_types::{PaymentTerms, PaymentTermsInput, Term};

use crate::api::{self, ApiError};

/// A term in words, e.g. "100% in 30 days".
pub fn describe(term: &Term) -> String {
    let when = match term.due_basis.as_str() {
        "days_after_month_end" => format!("{} days after the month ends", term.credit_days),
        "months_after_month_end" => match term.credit_months {
            0 => "at the end of the month".to_owned(),
            1 => "at the end of next month".to_owned(),
            n => format!("at the end of the month, {n} months on"),
        },
        _ if term.credit_days == 0 => "on the invoice date".to_owned(),
        _ => format!("in {} days", term.credit_days),
    };
    let discount = match (&term.discount_percent, term.discount_days) {
        (Some(p), Some(d)) => format!(", {p}% off if paid within {d} days"),
        _ => String::new(),
    };
    format!("{}% {when}{discount}", term.invoice_portion)
}

/// One editable instalment row.
#[derive(Clone, Copy)]
struct Row {
    portion: RwSignal<String>,
    basis: RwSignal<String>,
    count: RwSignal<String>,
}

impl Row {
    fn new(portion: &str, basis: &str, count: u32) -> Self {
        Self {
            portion: RwSignal::new(portion.to_owned()),
            basis: RwSignal::new(basis.to_owned()),
            count: RwSignal::new(count.to_string()),
        }
    }

    fn term(&self) -> Term {
        let basis = self.basis.get_untracked();
        let count = self.count.get_untracked().trim().parse().unwrap_or(0);
        let months = basis == "months_after_month_end";
        Term {
            invoice_portion: self.portion.get_untracked().trim().to_owned(),
            credit_days: if months { 0 } else { count },
            credit_months: if months { count } else { 0 },
            due_basis: basis,
            ..Default::default()
        }
    }
}

#[component]
pub fn PaymentTermsView(on_signed_out: Callback<()>) -> impl IntoView {
    let list = RwSignal::new(None::<Result<Vec<PaymentTerms>, ApiError>>);
    let message = RwSignal::new(None::<(bool, String)>);
    let editing = RwSignal::new(false);
    let id = RwSignal::new(None::<i64>);
    let revision = RwSignal::new(None::<i32>);
    let name = RwSignal::new(String::new());
    let rows = RwSignal::new(Vec::<Row>::new());

    let reload = move |done: Option<String>| {
        spawn_local(async move {
            let result = api::payment_terms().await;
            if let Err(error) = &result
                && error.signed_out
            {
                on_signed_out.run(());
                return;
            }
            list.set(Some(result));
            if let Some(text) = done {
                message.set(Some((false, text)));
            }
        });
    };
    reload(None);

    let report = move |result: Result<String, ApiError>| match result {
        Ok(text) => {
            editing.set(false);
            reload(Some(text));
        }
        Err(error) if error.signed_out => on_signed_out.run(()),
        Err(error) => message.set(Some((true, error.message))),
    };

    let open = move |terms: Option<PaymentTerms>| {
        id.set(terms.as_ref().map(|t| t.id));
        revision.set(terms.as_ref().map(|t| t.revision));
        name.set(terms.as_ref().map(|t| t.name.clone()).unwrap_or_default());
        rows.set(match &terms {
            Some(t) => t
                .terms
                .iter()
                .map(|term| {
                    let count = if term.due_basis == "months_after_month_end" {
                        term.credit_months
                    } else {
                        term.credit_days
                    };
                    Row::new(&term.invoice_portion, &term.due_basis, count)
                })
                .collect(),
            None => vec![Row::new("100", "days_after_invoice", 30)],
        });
        message.set(None);
        editing.set(true);
    };

    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let input = PaymentTermsInput {
            name: name.get_untracked().trim().to_owned(),
            terms: rows.get_untracked().iter().map(Row::term).collect(),
            revision: revision.get_untracked(),
        };
        let target = id.get_untracked();
        spawn_local(async move {
            let result = api::save_payment_terms(target, &input).await;
            report(result.map(|t| format!("Saved {}.", t.name)));
        });
    };
    let delete = move |_| {
        let Some(target) = id.get_untracked() else {
            return;
        };
        let label = name.get_untracked();
        spawn_local(async move {
            let result = api::delete_payment_terms(target).await;
            report(result.map(|()| format!("Deleted {label}.")));
        });
    };

    view! {
        <header class="page-heading with-action">
            <div>
                <h1>"Payment terms"</h1>
                <p class="muted">"When invoices fall due: all at once, or in instalments. Give a party its terms on the party."</p>
            </div>
            <button class="button primary" type="button" on:click=move |_| open(None)>"New terms"</button>
        </header>
        <Show when=move || message.get().is_some()>
            {move || {
                let (error, text) = message.get().unwrap_or_default();
                view! {
                    <p class=if error { "status error" } else { "status notice" } role=if error { "alert" } else { "status" }>
                        {text}
                    </p>
                }
            }}
        </Show>
        <Show when=move || editing.get()>
            <form class="card party-form" on:submit=submit>
                <h2>{move || if id.get().is_some() { "Edit payment terms" } else { "New payment terms" }}</h2>
                <label class="field">
                    <span>"Name"</span>
                    <input required autofocus bind:value=name placeholder="e.g. 50% advance, rest in 30 days"/>
                </label>
                <fieldset class="address">
                    <legend>"Instalments (they must add up to 100%)"</legend>
                    {move || rows.get().into_iter().enumerate().map(|(index, row)| view! {
                        <div class="conversion">
                            <input aria-label="Portion" required inputmode="decimal" bind:value=row.portion/>
                            <span>"% due"</span>
                            <input aria-label="Count" required inputmode="numeric" bind:value=row.count/>
                            <select aria-label="Due rule" bind:value=row.basis>
                                <option value="days_after_invoice" selected=move || row.basis.get() == "days_after_invoice">"days after the invoice"</option>
                                <option value="days_after_month_end" selected=move || row.basis.get() == "days_after_month_end">"days after the month ends"</option>
                                <option value="months_after_month_end" selected=move || row.basis.get() == "months_after_month_end">"months on, at month end"</option>
                            </select>
                            <button class="link-button danger" type="button" on:click=move |_| {
                                rows.update(|r| { r.remove(index); });
                            }>"Remove"</button>
                        </div>
                    }).collect_view()}
                    <button class="link-button" type="button" on:click=move |_| {
                        rows.update(|r| r.push(Row::new("", "days_after_invoice", 0)));
                    }>"Add an instalment"</button>
                </fieldset>
                <div class="form-actions">
                    <button class="button primary" type="submit">"Save terms"</button>
                    <button class="button" type="button" on:click=move |_| editing.set(false)>"Cancel"</button>
                    <Show when=move || id.get().is_some()>
                        <button class="link-button danger" type="button" on:click=delete>"Delete"</button>
                    </Show>
                </div>
            </form>
        </Show>
        {move || match list.get() {
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(Err(error)) => view! { <p class="status error">{error.message}</p> }.into_any(),
            Some(Ok(all)) => view! {
                <div class="table-wrap">
                    <table class="list-view party-list">
                        <thead><tr><th>"Name"</th><th>"Due"</th><th class="num secondary">"Parties"</th></tr></thead>
                        <tbody>
                            {all.into_iter().map(|t| {
                                let summary = t.terms.iter().map(describe).collect::<Vec<_>>().join("; ");
                                let row = t.clone();
                                view! {
                                    <tr>
                                        <td>
                                            <button class="link-button" type="button" on:click=move |_| open(Some(row.clone()))>{t.name.clone()}</button>
                                        </td>
                                        <td>{summary}</td>
                                        <td class="num secondary">{t.used_by}</td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }.into_any(),
        }}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(basis: &str, days: u32, months: u32) -> Term {
        Term {
            invoice_portion: "100".into(),
            due_basis: basis.into(),
            credit_days: days,
            credit_months: months,
            ..Default::default()
        }
    }

    #[test]
    fn terms_read_as_words() {
        assert_eq!(
            describe(&term("days_after_invoice", 30, 0)),
            "100% in 30 days"
        );
        assert_eq!(
            describe(&term("days_after_invoice", 0, 0)),
            "100% on the invoice date"
        );
        assert_eq!(
            describe(&term("days_after_month_end", 15, 0)),
            "100% 15 days after the month ends"
        );
        assert_eq!(
            describe(&term("months_after_month_end", 0, 1)),
            "100% at the end of next month"
        );
        let mut early = term("days_after_invoice", 30, 0);
        early.discount_percent = Some("2".into());
        early.discount_days = Some(10);
        assert_eq!(
            describe(&early),
            "100% in 30 days, 2% off if paid within 10 days"
        );
    }
}
