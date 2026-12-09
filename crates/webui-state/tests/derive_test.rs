// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use webui_state::{find_state_by_dotted_path, StateRef, StateSource, WebUIState};

#[derive(WebUIState)]
#[webui(rename_all = "camelCase")]
struct Contact<'a> {
    id: u64,
    first_name: &'a str,
    last_name: String,
    favorite: bool,
    #[webui(rename = "avatarColor")]
    color: &'a str,
    #[webui(skip)]
    _internal_score: i32,
}

#[derive(WebUIState)]
#[webui(rename_all = "camelCase")]
struct PageState<'a, T> {
    page: &'a str,
    contacts: Vec<Contact<'a>>,
    selected: Option<T>,
    groups: &'static [&'static str],
}

#[derive(WebUIState)]
struct EmptyUnit;

#[test]
fn derive_webui_state_borrows_fields_and_supports_rename_skip_and_generics() {
    let first = "Sarah";
    let state = PageState {
        page: "contacts",
        contacts: vec![Contact {
            id: 42,
            first_name: first,
            last_name: "Chen".to_string(),
            favorite: true,
            color: "#4A90D9",
            _internal_score: 99,
        }],
        selected: Some("item-1"),
        groups: &["Family", "Work"],
    };

    assert_eq!(
        find_state_by_dotted_path("page", &state).and_then(StateRef::as_str),
        Some("contacts")
    );
    assert_eq!(
        find_state_by_dotted_path("contacts.length", &state).and_then(StateRef::as_u64),
        Some(1)
    );
    assert_eq!(
        find_state_by_dotted_path("groups.length", &state).and_then(StateRef::as_u64),
        Some(2)
    );
    assert_eq!(
        find_state_by_dotted_path("selected", &state).and_then(StateRef::as_str),
        Some("item-1")
    );

    let contacts = find_state_by_dotted_path("contacts", &state)
        .and_then(StateRef::as_array)
        .expect("contacts array");
    let c0 = contacts.get(0).expect("first contact");
    let borrowed_first = c0
        .get("firstName")
        .and_then(StateRef::as_str)
        .expect("firstName");
    assert_eq!(borrowed_first, "Sarah");
    assert!(std::ptr::eq(borrowed_first.as_ptr(), first.as_ptr()));
    assert_eq!(c0.get("id").and_then(StateRef::as_u64), Some(42));
    assert_eq!(c0.get("favorite").and_then(StateRef::as_bool), Some(true));
    assert_eq!(
        c0.get("avatarColor").and_then(StateRef::as_str),
        Some("#4A90D9")
    );
    assert!(c0.get("_internal_score").is_none());
    assert!(c0.get("internalScore").is_none());

    let serialized = serde_json::to_string(&state.as_state_ref()).expect("serialize");
    let reparsed: serde_json::Value = serde_json::from_str(&serialized).expect("reparse");
    assert_eq!(reparsed, state.as_state_ref().to_value());
    assert_eq!(reparsed["contacts"][0]["firstName"], "Sarah");
    assert!(reparsed["contacts"][0].get("_internal_score").is_none());

    let unit = EmptyUnit;
    let unit_obj = unit.as_state_ref().as_object().expect("unit object");
    assert!(unit_obj.is_empty());
    assert_eq!(unit_obj.len(), 0);
}

struct NonStateMetadata(u32);

#[derive(WebUIState)]
struct WithSkippedGeneric<T, U> {
    zeta: T,
    alpha: &'static str,
    #[webui(skip)]
    _internal: U,
}

#[test]
fn derive_webui_state_omits_bounds_on_skipped_generics_and_matches_serde_key_order() {
    let state = WithSkippedGeneric {
        zeta: 10u64,
        alpha: "first",
        _internal: NonStateMetadata(999),
    };
    assert_eq!(state._internal.0, 999);
    assert_eq!(
        find_state_by_dotted_path("zeta", &state).and_then(StateRef::as_u64),
        Some(10)
    );
    assert_eq!(
        find_state_by_dotted_path("alpha", &state).and_then(StateRef::as_str),
        Some("first")
    );

    let obj = state.as_state_ref().as_object().expect("object");
    let mut visited = Vec::new();
    obj.for_each_entry(&mut |k, _| visited.push(k));
    let expected = if webui_state::serde_json_preserves_order() {
        vec!["zeta", "alpha"]
    } else {
        vec!["alpha", "zeta"]
    };
    assert_eq!(visited, expected);
    assert_eq!(obj.entry_at(0).map(|(k, _)| k), Some(expected[0]));
    assert_eq!(obj.entry_at(1).map(|(k, _)| k), Some(expected[1]));
}
