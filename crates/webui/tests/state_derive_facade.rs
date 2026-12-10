// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;

use webui::{Protocol, RenderOptions, ResponseWriter, WebUIHandler, WebUIProtocol, WebUIState};
use webui_protocol::{FragmentList, WebUIFragment};

#[derive(WebUIState)]
#[webui(rename_all = "camelCase")]
struct FacadeItem<'a> {
    display_name: &'a str,
    count: usize,
}

#[derive(WebUIState)]
#[webui(rename_all = "camelCase")]
struct FacadeState<'a> {
    page_title: &'a str,
    items: Vec<FacadeItem<'a>>,
}

struct CaptureWriter(String);

impl ResponseWriter for CaptureWriter {
    fn write(&mut self, content: &str) -> webui::HandlerResult<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> webui::HandlerResult<()> {
        Ok(())
    }
}

#[test]
fn derive_webui_state_compiles_through_webui_facade_without_crate_override() {
    let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>"),
                    WebUIFragment::signal("pageTitle", false),
                    WebUIFragment::raw("</h1><ul>"),
                    WebUIFragment::for_loop("item", "items", "item-body"),
                    WebUIFragment::raw("</ul>"),
                ],
                contains_boundary: false,
            },
        ),
        (
            "item-body".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<li>"),
                    WebUIFragment::signal("item.displayName", false),
                    WebUIFragment::raw(":"),
                    WebUIFragment::signal("item.count", false),
                    WebUIFragment::raw("</li>"),
                ],
                contains_boundary: false,
            },
        ),
    ])));

    let state = FacadeState {
        page_title: "Facade Derive",
        items: vec![
            FacadeItem {
                display_name: "Alpha",
                count: 1,
            },
            FacadeItem {
                display_name: "Beta",
                count: 2,
            },
        ],
    };

    let handler = WebUIHandler::new();
    let mut writer = CaptureWriter(String::new());
    handler
        .render(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .expect("render with facade-derived WebUIState should succeed");
    assert_eq!(
        writer.0,
        "<h1>Facade Derive</h1><ul><li>Alpha:1</li><li>Beta:2</li></ul>"
    );
}
