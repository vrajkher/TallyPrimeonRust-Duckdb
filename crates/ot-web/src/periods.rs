//! Fiscal years and accounting periods (roadmap step 1.9b).

use leptos::{prelude::*, task::spawn_local};
use ot_api_types::{AccountingPeriod, FiscalYear};

use crate::api::{self, ApiError};

#[component]
pub fn PeriodsView(on_signed_out: Callback<()>) -> impl IntoView {
    let years = RwSignal::new(None::<Result<Vec<FiscalYear>, ApiError>>);
    let periods = RwSignal::new(Vec::<AccountingPeriod>::new());
    let message = RwSignal::new(None::<(bool, String)>);

    // Fetches both lists, then shows `done`, so a message matches what is listed.
    let reload = move |done: Option<String>| {
        spawn_local(async move {
            let result = api::fiscal_years().await;
            if let Err(error) = &result
                && error.signed_out
            {
                on_signed_out.run(());
                return;
            }
            let fetched = api::accounting_periods().await.unwrap_or_default();
            years.set(Some(result));
            periods.set(fetched);
            if let Some(text) = done {
                message.set(Some((false, text)));
            }
        });
    };
    reload(None);

    let report = move |result: Result<String, ApiError>| match result {
        Ok(text) => reload(Some(text)),
        Err(error) if error.signed_out => on_signed_out.run(()),
        Err(error) => message.set(Some((true, error.message))),
    };

    let next_year = move |_| {
        spawn_local(async move {
            let result = api::add_next_fiscal_year().await;
            report(result.map(|y| format!("Added fiscal year {}.", y.name)));
        });
    };

    view! {
        <header class="page-heading">
            <h1>"Fiscal years and periods"</h1>
            <p class="muted">"Close a period once its books are final: postings dated inside a closed period are refused until it is reopened."</p>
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
        <section class="card masters-section">
            <div class="section-heading">
                <h2>"Fiscal years"</h2>
                <button class="button" type="button" on:click=next_year>"Add the next year"</button>
            </div>
            {move || match years.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(error)) => view! { <p class="status error">{error.message}</p> }.into_any(),
                Some(Ok(list)) if list.is_empty() => view! {
                    <p class="muted">"No fiscal year yet. The company setup records the first one."</p>
                }.into_any(),
                Some(Ok(list)) => view! {
                    <div class="table-wrap">
                        <table class="list-view party-list">
                            <thead><tr><th>"Year"</th><th>"From"</th><th>"To"</th><th><span class="visually-hidden">"Actions"</span></th></tr></thead>
                            <tbody>
                                {list.into_iter().map(|y| {
                                    let (id, name) = (y.id, y.name.clone());
                                    view! {
                                        <tr>
                                            <td>{y.name}{y.is_short_year.then_some(" (short)")}</td>
                                            <td>{y.start_date}</td>
                                            <td>{y.end_date}</td>
                                            <td class="num">
                                                <button class="link-button" type="button" on:click=move |_| {
                                                    let name = name.clone();
                                                    spawn_local(async move {
                                                        let result = api::add_monthly_periods(id).await;
                                                        report(result.map(|added| format!("Added {} monthly periods to {name}.", added.len())));
                                                    });
                                                }>"Add monthly periods"</button>
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any(),
            }}
        </section>
        <section class="card masters-section">
            <h2>"Accounting periods"</h2>
            {move || {
                let list = periods.get();
                if list.is_empty() {
                    return view! { <p class="muted">"No periods yet. Add monthly periods to a fiscal year."</p> }.into_any();
                }
                view! {
                    <div class="table-wrap">
                        <table class="list-view party-list">
                            <thead><tr><th>"Period"</th><th>"From"</th><th>"To"</th><th>"Status"</th><th><span class="visually-hidden">"Actions"</span></th></tr></thead>
                            <tbody>
                                {list.into_iter().map(|p| {
                                    let (id, closed) = (p.id, p.closed);
                                    let (name, name2) = (p.name.clone(), p.name.clone());
                                    view! {
                                        <tr class=if closed { "closed" } else { "" }>
                                            <td>{p.name}</td>
                                            <td>{p.start_date}</td>
                                            <td>{p.end_date}</td>
                                            <td>{if closed { "Closed" } else { "Open" }}</td>
                                            <td class="num"><div class="actions-cell">
                                                <button class="link-button" type="button" on:click=move |_| {
                                                    let name = name.clone();
                                                    spawn_local(async move {
                                                        let result = api::set_period_closed(id, !closed).await;
                                                        let verb = if closed { "Reopened" } else { "Closed" };
                                                        report(result.map(|_| format!("{verb} {name}.")));
                                                    });
                                                }>{if closed { "Reopen" } else { "Close" }}</button>
                                                <Show when=move || !closed>
                                                    {
                                                        let name = name2.clone();
                                                        view! {
                                                            <button class="link-button danger" type="button" on:click=move |_| {
                                                                let name = name.clone();
                                                                spawn_local(async move {
                                                                    let result = api::delete_accounting_period(id).await;
                                                                    report(result.map(|()| format!("Deleted {name}.")));
                                                                });
                                                            }>"Delete"</button>
                                                        }
                                                    }
                                                </Show>
                                                </div>
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any()
            }}
        </section>
    }
}
