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

#[derive(WebUIState)]
struct RecursiveOnly<T> {
    next: Option<Box<RecursiveOnly<T>>>,
    #[webui(skip)]
    _marker: core::marker::PhantomData<T>,
}

#[derive(WebUIState)]
struct RecursivePlain<T> {
    value: T,
    next: Option<Box<RecursivePlain<T>>>,
}

#[derive(WebUIState)]
struct RecursiveValueNode<'a, T, U> {
    label: &'a str,
    value: T,
    next: Option<Box<RecursiveValueNode<'a, T, U>>>,
    children: Vec<RecursiveValueNode<'a, T, U>>,
    #[webui(skip)]
    _meta: U,
}

#[test]
fn derive_webui_state_supports_recursive_generic_structs() {
    // Self-recursive generic struct without requiring T: StateSource when T is skipped.
    let chain: RecursiveOnly<NonStateMetadata> = RecursiveOnly {
        next: Some(Box::new(RecursiveOnly {
            next: None,
            _marker: core::marker::PhantomData,
        })),
        _marker: core::marker::PhantomData,
    };
    assert!(find_state_by_dotted_path("next", &chain).is_some());
    assert!(find_state_by_dotted_path("next.next", &chain).is_some_and(StateRef::is_null));

    let list = RecursivePlain {
        value: "head",
        next: Some(Box::new(RecursivePlain {
            value: "tail",
            next: None,
        })),
    };
    assert_eq!(
        find_state_by_dotted_path("next.value", &list).and_then(StateRef::as_str),
        Some("tail")
    );

    // Recursive generic struct with both exposed generic field (T) and skipped generic (U).
    let root = RecursiveValueNode {
        label: "root",
        value: 1u64,
        next: Some(Box::new(RecursiveValueNode {
            label: "second",
            value: 2u64,
            next: None,
            children: Vec::new(),
            _meta: NonStateMetadata(20),
        })),
        children: vec![RecursiveValueNode {
            label: "child",
            value: 3u64,
            next: None,
            children: Vec::new(),
            _meta: NonStateMetadata(30),
        }],
        _meta: NonStateMetadata(10),
    };
    assert_eq!(root._meta.0, 10);
    assert_eq!(
        find_state_by_dotted_path("next.label", &root).and_then(StateRef::as_str),
        Some("second")
    );
    assert_eq!(
        find_state_by_dotted_path("next.value", &root).and_then(StateRef::as_u64),
        Some(2)
    );
    assert_eq!(
        find_state_by_dotted_path("children.length", &root).and_then(StateRef::as_u64),
        Some(1)
    );
    let as_json = root.as_state_ref().to_value();
    assert_eq!(as_json["label"], "root");
    assert_eq!(as_json["next"]["label"], "second");
    assert_eq!(as_json["children"][0]["value"], 3);
}

#[test]
fn derive_typed_field_hashes_match_shared_field_key_hash() {
    use webui_state::{
        field_key_hash, FieldProbe, FieldTag, TypedDynRef, TypedField, TypedStateFieldFallback,
    };

    #[derive(WebUIState)]
    #[webui(crate = "webui_state", rename_all = "camelCase")]
    struct HashCheck {
        plain_title: String,
        #[webui(rename = "custom-key")]
        renamed: u64,
    }

    const H_PLAIN: u64 = field_key_hash("plainTitle");
    const H_RENAMED: u64 = field_key_hash("custom-key");
    const H_MISSING: u64 = field_key_hash("missing");

    fn project_plain<'a, T: TypedField<'a, H_PLAIN, &'a String>>(v: T) -> &'a String {
        v.webui_typed_field(FieldTag::<H_PLAIN>, "plainTitle")
    }
    fn project_renamed<'a, T: TypedField<'a, H_RENAMED, &'a u64>>(v: T) -> &'a u64 {
        v.webui_typed_field(FieldTag::<H_RENAMED>, "custom-key")
    }

    let s = HashCheck {
        plain_title: "ok".to_owned(),
        renamed: 7,
    };
    assert_eq!(project_plain(&s), "ok");
    assert_eq!(*project_renamed(&s), 7);
    let absent: TypedDynRef<'_> = (&FieldProbe::<_, H_MISSING>(&s)).webui_typed_field("missing");
    assert!(absent.0.is_none());
}

#[test]
fn derive_handles_self_in_fields_bounds_and_where_clauses() {
    use webui_state::{field_key_hash, FieldProbe, TypedFieldLookup};

    #[derive(WebUIState)]
    #[webui(crate = "webui_state")]
    struct SelfTree {
        label: String,
        next: Option<Box<Self>>,
        children: Vec<Self>,
    }

    #[derive(WebUIState)]
    #[webui(crate = "webui_state")]
    struct GenericSelfTree<T>
    where
        Self: Sized,
    {
        value: T,
        children: Vec<Self>,
    }

    let leaf = SelfTree {
        label: "leaf".to_owned(),
        next: None,
        children: Vec::new(),
    };
    let root = SelfTree {
        label: "root".to_owned(),
        next: Some(Box::new(SelfTree {
            label: "next".to_owned(),
            next: None,
            children: Vec::new(),
        })),
        children: vec![leaf],
    };
    const H_CHILDREN: u64 = field_key_hash("children");
    const H_NEXT: u64 = field_key_hash("next");
    const H_LABEL: u64 = field_key_hash("label");

    let children: &Vec<SelfTree> =
        (&FieldProbe::<_, H_CHILDREN>(&root)).webui_typed_field("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].label, "leaf");
    let next_label =
        (&FieldProbe::<_, H_LABEL>((&FieldProbe::<_, H_NEXT>(&root)).webui_typed_field("next")))
            .webui_typed_field("label");
    assert_eq!(
        next_label,
        webui_state::TypedMaybe::Present(&"next".to_owned())
    );

    let g = GenericSelfTree {
        value: 42u64,
        children: Vec::new(),
    };
    let g_children: &Vec<GenericSelfTree<u64>> =
        (&FieldProbe::<_, H_CHILDREN>(&g)).webui_typed_field("children");
    assert!(g_children.is_empty());
}

mod pub_struct_with_private_nested_item {
    use webui_state::{field_key_hash, FieldProbe, StateSource, TypedFieldLookup, WebUIState};

    #[derive(WebUIState)]
    #[webui(crate = "webui_state")]
    struct PrivateItem {
        name: String,
    }

    #[derive(WebUIState)]
    #[webui(crate = "webui_state")]
    pub struct PublicPage {
        items: Vec<PrivateItem>,
        #[allow(private_interfaces)]
        pub featured: PrivateItem,
        pub title: String,
    }

    impl PublicPage {
        pub fn sample() -> Self {
            Self {
                items: vec![PrivateItem {
                    name: "secret-item".to_owned(),
                }],
                featured: PrivateItem {
                    name: "featured-secret".to_owned(),
                },
                title: "Public Title".to_owned(),
            }
        }
    }

    #[test]
    fn public_struct_with_private_and_public_fields_of_private_type_compiles() {
        let page = PublicPage::sample();
        const H_ITEMS: u64 = field_key_hash("items");
        const H_FEATURED: u64 = field_key_hash("featured");
        const H_NAME: u64 = field_key_hash("name");
        let items: &Vec<PrivateItem> =
            (&FieldProbe::<_, H_ITEMS>(&page)).webui_typed_field("items");
        assert_eq!(items[0].name, "secret-item");
        let featured: &PrivateItem =
            (&FieldProbe::<_, H_FEATURED>(&page)).webui_typed_field("featured");
        let featured_name: &String = (&FieldProbe::<_, H_NAME>(featured)).webui_typed_field("name");
        assert_eq!(featured_name, "featured-secret");
        assert_eq!(page.as_state_ref().to_value()["title"], "Public Title");
    }
}
