//! Cost centres and accounting dimensions (roadmap step 1.9c).

use leptos::{prelude::*, task::spawn_local};
use ot_api_types::{AccountingDimension, CostCentre, CostCentreInput};

use crate::api::{self, ApiError};

/// The tree in display order, with each centre's depth.
pub fn ordered(centres: &[CostCentre]) -> Vec<(usize, CostCentre)> {
    fn walk(
        centres: &[CostCentre],
        parent: Option<i64>,
        depth: usize,
        out: &mut Vec<(usize, CostCentre)>,
    ) {
        for centre in centres.iter().filter(|c| c.parent_id == parent) {
            out.push((depth, centre.clone()));
            if depth < 32 {
                walk(centres, Some(centre.id), depth + 1, out);
            }
        }
    }
    let mut out = Vec::with_capacity(centres.len());
    walk(centres, None, 0, &mut out);
    out
}

#[component]
pub fn CostCentresView(on_signed_out: Callback<()>) -> impl IntoView {
    let centres = RwSignal::new(None::<Result<Vec<CostCentre>, ApiError>>);
    let dimensions = RwSignal::new(Vec::<AccountingDimension>::new());
    let message = RwSignal::new(None::<(bool, String)>);

    let reload = move |done: Option<String>| {
        spawn_local(async move {
            let result = api::cost_centres().await;
            if let Err(error) = &result
                && error.signed_out
            {
                on_signed_out.run(());
                return;
            }
            let fetched = api::accounting_dimensions().await.unwrap_or_default();
            centres.set(Some(result));
            dimensions.set(fetched);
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

    let name = RwSignal::new(String::new());
    let parent = RwSignal::new(String::new());
    let is_group = RwSignal::new(false);
    let add_centre = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let input = CostCentreInput {
            name: name.get_untracked().trim().to_owned(),
            parent_id: parent.get_untracked().parse().ok(),
            is_group: is_group.get_untracked(),
            ..Default::default()
        };
        spawn_local(async move {
            let result = api::add_cost_centre(&input).await;
            if result.is_ok() {
                name.set(String::new());
                is_group.set(false);
            }
            report(result.map(|c| format!("Added the cost centre {}.", c.name)));
        });
    };

    let new_dimension = RwSignal::new(String::new());
    let add_dimension = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let label = new_dimension.get_untracked();
        spawn_local(async move {
            let result = api::add_accounting_dimension(label.trim()).await;
            if result.is_ok() {
                new_dimension.set(String::new());
            }
            report(result.map(|d| format!("Added the dimension {}.", d.name)));
        });
    };

    let groups = move || match centres.get() {
        Some(Ok(list)) => ordered(&list)
            .into_iter()
            .filter(|(_, c)| c.is_group)
            .collect(),
        _ => Vec::new(),
    };

    view! {
        <header class="page-heading">
            <h1>"Cost centres"</h1>
            <p class="muted">"Where income and expenses belong, as a tree under the company. Centres that postings use keep their name and place."</p>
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
            <h2>"Cost centre tree"</h2>
            {move || match centres.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(error)) => view! { <p class="status error">{error.message}</p> }.into_any(),
                Some(Ok(list)) => view! {
                    <div class="table-wrap">
                        <table class="list-view party-list centre-tree">
                            <thead><tr><th>"Cost centre"</th><th>"Kind"</th><th class="secondary">"Postings"</th><th><span class="visually-hidden">"Actions"</span></th></tr></thead>
                            <tbody>
                                {ordered(&list).into_iter().map(|(depth, c)| {
                                    let (id, label) = (c.id, c.name.clone());
                                    let has_children = list.iter().any(|other| other.parent_id == Some(c.id));
                                    let removable = c.parent_id.is_some() && !c.used && !has_children;
                                    view! {
                                        <tr class=if c.is_group { "group" } else { "ledger" }>
                                            <td style=format!("padding-left: {}px", 14 + depth * 20)>{c.name}</td>
                                            <td>{if c.is_group { "Group" } else { "Centre" }}</td>
                                            <td class="secondary">{if c.used { "Yes" } else { "" }}</td>
                                            <td class="num">
                                                <Show when=move || removable>
                                                    {
                                                        let label = label.clone();
                                                        view! {
                                                            <button class="link-button danger" type="button" on:click=move |_| {
                                                                let label = label.clone();
                                                                spawn_local(async move {
                                                                    let result = api::delete_cost_centre(id).await;
                                                                    report(result.map(|()| format!("Deleted {label}.")));
                                                                });
                                                            }>"Delete"</button>
                                                        }
                                                    }
                                                </Show>
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any(),
            }}
            <form class="inline-form" on:submit=add_centre>
                <label class="field">
                    <span>"Name"</span>
                    <input required bind:value=name placeholder="e.g. Surat branch"/>
                </label>
                <label class="field">
                    <span>"Under"</span>
                    <select aria-label="Under" required bind:value=parent>
                        <option value="">"Choose a group"</option>
                        {move || groups().into_iter().map(|(depth, g)| view! {
                            <option value=g.id.to_string()>{format!("{}{}", "· ".repeat(depth), g.name)}</option>
                        }).collect_view()}
                    </select>
                </label>
                <label class="check">
                    <input type="checkbox" bind:checked=is_group/>
                    <span>"Group of centres"</span>
                </label>
                <button class="button primary" type="submit">"Add cost centre"</button>
            </form>
        </section>
        <section class="card masters-section">
            <h2>"Accounting dimensions"</h2>
            <p class="muted">"Other ways to tag postings, such as Branch or Project."</p>
            {move || dimensions.get().into_iter().map(|d| {
                let value = RwSignal::new(String::new());
                let id = d.id;
                view! {
                    <div class="dimension">
                        <h3>{d.name}</h3>
                        <ul class="chips">
                            {d.values.into_iter().map(|v| {
                                let (value_id, label) = (v.id, v.name.clone());
                                view! {
                                    <li>
                                        {v.name}
                                        <button class="link-button danger" type="button" aria-label=format!("Remove {label}") on:click=move |_| {
                                            let label = label.clone();
                                            spawn_local(async move {
                                                let result = api::delete_dimension_value(value_id).await;
                                                report(result.map(|()| format!("Removed {label}.")));
                                            });
                                        }>"×"</button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                        <form class="inline-form" on:submit=move |event: leptos::ev::SubmitEvent| {
                            event.prevent_default();
                            let text = value.get_untracked();
                            spawn_local(async move {
                                let result = api::add_dimension_value(id, text.trim()).await;
                                if result.is_ok() {
                                    value.set(String::new());
                                }
                                report(result.map(|d| format!("Added {} to {}.", text.trim(), d.name)));
                            });
                        }>
                            <input aria-label="New value" required bind:value=value placeholder="New value"/>
                            <button class="button" type="submit">"Add value"</button>
                        </form>
                    </div>
                }
            }).collect_view()}
            <form class="inline-form" on:submit=add_dimension>
                <label class="field">
                    <span>"New dimension"</span>
                    <input required bind:value=new_dimension placeholder="e.g. Branch"/>
                </label>
                <button class="button primary" type="submit">"Add dimension"</button>
            </form>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn centre(id: i64, parent: Option<i64>, name: &str) -> CostCentre {
        CostCentre {
            id,
            name: name.into(),
            parent_id: parent,
            is_group: parent.is_none() || id < 10,
            number: None,
            disabled: false,
            used: false,
        }
    }

    #[test]
    fn the_tree_is_listed_depth_first() {
        let list = vec![
            centre(3, Some(1), "Projects"),
            centre(1, None, "Shree Traders"),
            centre(2, Some(1), "Branches"),
            centre(11, Some(2), "Surat"),
        ];
        let names: Vec<(usize, String)> = ordered(&list)
            .into_iter()
            .map(|(depth, c)| (depth, c.name))
            .collect();
        assert_eq!(
            names,
            [
                (0, "Shree Traders".to_owned()),
                (1, "Projects".to_owned()),
                (1, "Branches".to_owned()),
                (2, "Surat".to_owned()),
            ]
        );
    }
}
