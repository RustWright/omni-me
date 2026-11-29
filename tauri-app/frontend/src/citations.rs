//! Titles for citation chips, resolved from the device's own records.
//!
//! A citation carries kind and id only, so a renamed record still cites
//! correctly; the current title is looked up here. A chip that resolves nothing
//! shows its kind, since an id would be worse than useless.

use std::collections::HashMap;

use dioxus::prelude::*;

use crate::bridge;

pub type Titles = HashMap<(String, String), String>;

/// Current titles for `(kind, id)` pairs, empty until the lookup lands. Citations
/// never change after they are written, so this reads once per mount.
pub fn use_citation_titles(refs: Vec<(String, String)>) -> Titles {
    let titles = use_resource(move || {
        let refs = refs.clone();
        async move {
            if refs.is_empty() {
                return Titles::new();
            }
            match bridge::invoke_citation_titles(refs).await {
                Ok(rows) => rows
                    .into_iter()
                    .map(|(kind, id, title)| ((kind, id), title))
                    .collect(),
                Err(e) => {
                    web_sys::console::warn_1(&wasm_bindgen::JsValue::from_str(&format!(
                        "citation_titles failed, chips show kinds: {e}"
                    )));
                    Titles::new()
                }
            }
        }
    });
    titles.read().clone().unwrap_or_default()
}

/// The chip's text: the resolved title, then any title the wire carried, then the kind.
pub fn chip_label(titles: &Titles, kind: &str, id: &str, carried: Option<&String>) -> String {
    titles
        .get(&(kind.to_string(), id.to_string()))
        .or(carried)
        .cloned()
        .unwrap_or_else(|| kind.to_string())
}

/// Open a person's view from anywhere (ruling 119).
pub fn open_person(id: String) {
    crate::request_nav(crate::NavTarget {
        tab: crate::Tab::People,
        intent: Some(crate::NavIntent::Person { id }),
    });
}

/// One citation chip. A named person opens their view; an unnamed one (People off, or gone)
/// stays a plain chip, since the tap would lead nowhere.
#[component]
pub fn CitationChip(kind: String, id: String, label: String, named: bool) -> Element {
    if kind == "person" && named {
        rsx! {
            button {
                class: "text-obsidian-accent text-xs px-1.5 py-0.5 rounded bg-obsidian-accent/10 active:opacity-60",
                onclick: move |_| open_person(id.clone()),
                "{label} ›"
            }
        }
    } else {
        rsx! {
            span { class: "text-obsidian-text-muted text-xs px-1.5 py-0.5 rounded bg-obsidian-border/10",
                "{label}"
            }
        }
    }
}

/// Each cited person's names: the full name, then the aliases he confirmed. Empty until read.
pub fn use_person_names(ids: Vec<String>) -> Vec<(String, Vec<String>)> {
    let names = use_resource(move || {
        let ids = ids.clone();
        async move {
            let mut out = Vec::new();
            for id in ids {
                if let Ok(Some(v)) = bridge::invoke_person_view(id.clone()).await {
                    out.push((id, std::iter::once(v.name).chain(v.also).collect()));
                }
            }
            out
        }
    });
    names.read().clone().unwrap_or_default()
}

/// A run of an answer's text: plain, or a person's name to tap.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Text(String),
    Person { id: String, text: String },
}

/// Split an answer at the names of the people it read (his call: only those, never every name
/// on file). Whole names and confirmed aliases only, whole words, exact case: a name part such
/// as a shared surname is never matched, and a name two read people share links neither.
pub fn link_people(text: &str, people: &[(String, Vec<String>)]) -> Vec<Piece> {
    let mut needles: Vec<(&str, &str)> = Vec::new();
    for (id, names) in people {
        for n in names
            .iter()
            .map(|n| n.trim())
            .filter(|n| n.chars().count() >= 2)
        {
            let shared = people
                .iter()
                .any(|(other, ns)| other != id && ns.iter().any(|o| o.trim() == n));
            if !shared && !needles.iter().any(|(_, x)| *x == n) {
                needles.push((id, n));
            }
        }
    }
    needles.sort_by_key(|(_, n)| std::cmp::Reverse(n.len()));

    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let before = text[..i].chars().next_back();
        let hit = needles.iter().find(|(_, n)| {
            rest.starts_with(n) && !word(before) && !word(rest[n.len()..].chars().next())
        });
        match hit {
            Some((id, n)) => {
                if !plain.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut plain)));
                }
                out.push(Piece::Person {
                    id: id.to_string(),
                    text: n.to_string(),
                });
                i += n.len();
            }
            None => {
                let c = rest.chars().next().unwrap_or_default();
                plain.push(c);
                i += c.len_utf8();
            }
        }
    }
    if !plain.is_empty() {
        out.push(Piece::Text(plain));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> Vec<(String, Vec<String>)> {
        vec![("rc".into(), vec!["Robert Chen".into(), "Bobby".into()])]
    }

    fn linked(pieces: &[Piece]) -> Vec<&str> {
        pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Person { text, .. } => Some(text.as_str()),
                Piece::Text(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_read_person_links_by_full_name_and_alias_only() {
        let text = "Robert Chen said Bobby would. Robert's email; Sarah too.";
        let pieces = link_people(text, &rc());
        assert_eq!(linked(&pieces), ["Robert Chen", "Bobby"]);
        let back: String = pieces
            .iter()
            .map(|p| match p {
                Piece::Text(t) | Piece::Person { text: t, .. } => t.as_str(),
            })
            .collect();
        assert_eq!(back, text, "nothing dropped or reordered");
    }

    #[test]
    fn whole_words_and_exact_case_only() {
        let pieces = link_people("Bobbyann and bobby and Bobby, é Bobby.", &rc());
        assert_eq!(linked(&pieces), ["Bobby", "Bobby"]);
    }

    #[test]
    fn a_name_two_read_people_share_links_neither() {
        let people = vec![
            (
                "a".to_string(),
                vec!["Sarah Okafor".to_string(), "Sarah".to_string()],
            ),
            ("b".to_string(), vec!["Sarah".to_string()]),
        ];
        let pieces = link_people("Sarah met Sarah Okafor.", &people);
        assert_eq!(linked(&pieces), ["Sarah Okafor"]);
    }

    #[test]
    fn nobody_read_means_plain_text() {
        assert_eq!(
            link_people("Robert Chen", &[]),
            vec![Piece::Text("Robert Chen".into())]
        );
    }

    #[test]
    fn a_resolved_title_wins_and_an_unresolved_chip_shows_its_kind() {
        let mut titles = Titles::new();
        titles.insert(("note".into(), "n1".into()), "Tax plan".into());
        assert_eq!(chip_label(&titles, "note", "n1", None), "Tax plan");
        assert_eq!(chip_label(&titles, "note", "n2", None), "note");
        let carried = "Old title".to_string();
        assert_eq!(
            chip_label(&titles, "note", "n2", Some(&carried)),
            "Old title"
        );
    }
}
