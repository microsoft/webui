// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! FACE (`WebUIFormElement` and `static formAssociated = true`) conformance
//! across both exact bundle proof and default source projection.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use webui_projection::{analyze_sources, Import, Module};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new() -> Result<Self, std::io::Error> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("webui-projection-form-{}-{id}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

use crate::support::{
    edge, failure, framework, framework_form, graph, keys, module, single, success, FRAMEWORK,
    FRAMEWORK_FORM,
};

#[test]
fn form_element_named_aliased_and_namespace_imports_prove_disabled_and_local_keys() {
    for (source, tag, expected) in [
        (
            "import { WebUIFormElement } from '@microsoft/webui-framework/form.js';
             import { attr, observable } from '@microsoft/webui-framework';
             class TextField extends WebUIFormElement {
               @attr name = '';
               @observable value = '';
             }
             TextField.define('text-field');",
            "text-field",
            &["disabled", "name", "value"][..],
        ),
        (
            "import { WebUIFormElement as FormBase } from '@microsoft/webui-framework/form.js';
             class BareField extends FormBase {}
             BareField.define('bare-field');",
            "bare-field",
            &["disabled"][..],
        ),
        (
            "import * as form from '@microsoft/webui-framework/form.js';
             import { attr } from '@microsoft/webui-framework';
             class NsField extends form.WebUIFormElement {
               @attr({ mode: 'boolean' }) required = false;
             }
             NsField.define('ns-field');",
            "ns-field",
            &["disabled", "required"][..],
        ),
    ] {
        let g = graph([(
            "/app/field.ts",
            module(source, vec![framework(), framework_form()]),
        )]);
        success(&g, &[(tag, "/app/field.ts", expected)]);
    }
}

#[test]
fn form_element_reexport_multihop_inheritance_and_factory_composition_preserve_lineage() {
    let g = graph([
        (
            "/app/form-barrel.ts",
            module(
                "export { WebUIFormElement } from '@microsoft/webui-framework/form.js';",
                vec![framework_form()],
            ),
        ),
        (
            "/app/mixins.ts",
            module(
                "import { attr } from '@microsoft/webui-framework';
                 export function withName(Base) {
                   return class extends Base {
                     @attr name = '';
                   };
                 }",
                vec![framework()],
            ),
        ),
        (
            "/app/base-input.ts",
            module(
                "import { observable } from '@microsoft/webui-framework';
                 import { WebUIFormElement } from './form-barrel.js';
                 import { withName } from './mixins.js';
                 export class BaseInput extends withName(WebUIFormElement) {
                   @observable value = '';
                 }",
                vec![
                    framework(),
                    edge("./form-barrel.js", "/app/form-barrel.ts"),
                    edge("./mixins.js", "/app/mixins.ts"),
                ],
            ),
        ),
        (
            "/app/email-input.ts",
            module(
                "import { attr } from '@microsoft/webui-framework';
                 import { BaseInput } from './base-input.js';
                 class EmailInput extends BaseInput {
                   static override formAssociated = true;
                   @attr placeholder = '';
                 }
                 EmailInput.define('email-input');",
                vec![framework(), edge("./base-input.js", "/app/base-input.ts")],
            ),
        ),
    ]);
    success(
        &g,
        &[(
            "email-input",
            "/app/email-input.ts",
            &["disabled", "name", "placeholder", "value"],
        )],
    );
}

#[test]
fn package_resolved_form_subpath_alias_proves_form_element() {
    let form_module = Module {
        package_name: Some(FRAMEWORK.into()),
        ..module("export class WebUIFormElement {}", vec![])
    };
    let g = graph([
        (
            "/app/field.ts",
            module(
                "import { WebUIFormElement } from '../../../src/form.js';
                 import { attr } from '@microsoft/webui-framework';
                 class AliasField extends WebUIFormElement {
                   @attr label = '';
                 }
                 AliasField.define('alias-field');",
                vec![
                    framework(),
                    edge(
                        "../../../src/form.js",
                        "/packages/webui-framework/src/form.ts",
                    ),
                ],
            ),
        ),
        ("/packages/webui-framework/src/form.ts", form_module),
    ]);
    success(
        &g,
        &[("alias-field", "/app/field.ts", &["disabled", "label"])],
    );
}

#[test]
fn static_form_associated_on_webui_element_proves_exact_keys_without_disabled() {
    success(
        &single(
            "import { WebUIElement, attr, observable } from '@microsoft/webui-framework';
             class CustomToggle extends WebUIElement {
               static readonly formAssociated = true;
               protected readonly internals = this.attachInternals();
               @attr({ mode: 'boolean' }) checked = false;
               @observable touched = false;
               formDisabledCallback(_disabled: boolean): void {}
               formResetCallback(): void {}
             }
             CustomToggle.define('custom-toggle');",
        ),
        &[("custom-toggle", "/app/card.ts", &["checked", "touched"])],
    );
}

#[test]
fn mismatched_framework_subpath_and_unverified_form_package_are_not_falsely_proven() {
    // WebUIFormElement is NOT exported by the root entry.
    failure(
        &single(
            "import { WebUIFormElement, observable } from '@microsoft/webui-framework';
             class WrongEntry extends WebUIFormElement {
               @observable value = '';
             }
             WrongEntry.define('wrong-entry');",
        ),
        &["PROJ-C005"],
    );

    // WebUIElement is NOT exported by the form subpath.
    let wrong_subpath = graph([(
        "/app/wrong.ts",
        module(
            "import { WebUIElement } from '@microsoft/webui-framework/form.js';
             import { observable } from '@microsoft/webui-framework';
             class WrongSubpath extends WebUIElement {
               @observable value = '';
             }
             WrongSubpath.define('wrong-subpath');",
            vec![framework(), framework_form()],
        ),
    )]);
    failure(&wrong_subpath, &["PROJ-C005"]);

    // Spelling `@microsoft/webui-framework/form.js` without authoritative package identity
    // must never be accepted as framework lineage.
    let unverified = graph([(
        "/app/fake.ts",
        module(
            "import { WebUIFormElement } from '@microsoft/webui-framework/form.js';
             class FakeField extends WebUIFormElement {}
             FakeField.define('fake-field');",
            vec![Import {
                external: true,
                package_name: None,
                ..edge(FRAMEWORK_FORM, FRAMEWORK_FORM)
            }],
        ),
    )]);
    success(&unverified, &[]);
}

#[test]
fn source_projection_proves_form_element_and_static_form_associated_without_warnings(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = ScratchDir::new()?;
    let root = dir.path();

    let base_path = root.join("form-base.ts");
    fs::write(
        &base_path,
        "import { WebUIFormElement } from '@microsoft/webui-framework/form.js';
         import { attr } from '@microsoft/webui-framework';
         export class BaseFormField extends WebUIFormElement {
           @attr name = '';
         }",
    )?;

    let form_field_path = root.join("form-field.ts");
    fs::write(
        &form_field_path,
        "import { observable } from '@microsoft/webui-framework';
         import { BaseFormField } from './form-base.js';
         export class FormField extends BaseFormField {
           static formAssociated = true;
           @observable value = '';
           formResetCallback(): void { this.value = ''; }
         }
         FormField.define('form-field');",
    )?;

    let namespace_field_path = root.join("ns-form-field.ts");
    fs::write(
        &namespace_field_path,
        "import * as form from '@microsoft/webui-framework/form.js';
         import { attr } from '@microsoft/webui-framework';
         export class NsFormField extends form.WebUIFormElement {
           @attr({ mode: 'boolean' }) required = false;
         }
         NsFormField.define('ns-form-field');",
    )?;

    let manual_face_path = root.join("manual-face.ts");
    fs::write(
        &manual_face_path,
        "import { WebUIElement, attr } from '@microsoft/webui-framework';
         export class ManualFace extends WebUIElement {
           static readonly formAssociated = true;
           protected readonly internals = this.attachInternals();
           @attr value = '';
           formDisabledCallback(_disabled: boolean): void {}
         }
         ManualFace.define('manual-face');",
    )?;

    let wrong_root_path = root.join("wrong-root.ts");
    fs::write(
        &wrong_root_path,
        "import { WebUIFormElement } from '@microsoft/webui-framework';
         export class WrongRoot extends WebUIFormElement {}
         WrongRoot.define('wrong-root');",
    )?;

    let results = analyze_sources(
        root,
        [
            ("form-field", form_field_path.as_path()),
            ("ns-form-field", namespace_field_path.as_path()),
            ("manual-face", manual_face_path.as_path()),
            ("wrong-root", wrong_root_path.as_path()),
        ],
    );

    let form_field = results["form-field"]
        .as_ref()
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        form_field.hydration_keys,
        keys(&["disabled", "name", "value"])
    );
    assert_eq!(form_field.navigation_keys, form_field.hydration_keys);

    let ns_field = results["ns-form-field"]
        .as_ref()
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(ns_field.hydration_keys, keys(&["disabled", "required"]));
    assert_eq!(ns_field.navigation_keys, ns_field.hydration_keys);

    let manual_face = results["manual-face"]
        .as_ref()
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(manual_face.hydration_keys, keys(&["value"]));
    assert_eq!(manual_face.navigation_keys, manual_face.hydration_keys);

    assert!(
        results["wrong-root"].is_err(),
        "importing WebUIFormElement from root package must fail source projection"
    );
    Ok(())
}
