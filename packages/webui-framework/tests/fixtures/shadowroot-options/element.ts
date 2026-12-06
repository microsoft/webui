// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '../../../src/index.js';
import { startRuntime } from '../../../src/runtime.js';

/**
 * Form-associated custom element with ZERO custom `focus()` or `@click`
 * overrides — focus delegation relies solely on `shadowrootdelegatesfocus`.
 */
export class TestDelegatesField extends WebUIElement {
  static formAssociated = true;

  @observable value = '';
  @observable showHint = false;

  constructor() {
    super();
    this.attachInternals();
  }
}

export class TestRefTargetField extends WebUIElement {
  static formAssociated = true;

  @observable value = '';

  constructor() {
    super();
    this.attachInternals();
  }
}

export class TestClonableSerializable extends WebUIElement {}

export class TestPlainShadow extends WebUIElement {}

export class TestOptionsHost extends WebUIElement {
  @observable showDynamic = false;
}

TestDelegatesField.define('test-delegates-field');
TestRefTargetField.define('test-reftarget-field');
TestClonableSerializable.define('test-clonable-serializable');
TestPlainShadow.define('test-plain-shadow');
TestOptionsHost.define('test-options-host');
startRuntime();
