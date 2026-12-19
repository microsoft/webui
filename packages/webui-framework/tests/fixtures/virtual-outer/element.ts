// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '../../../src/virtual/fixed.js';
import { WebUIElement, observable } from '../../../src/index.js';
import { startRuntime } from '../../../src/runtime.js';
import { linkStyles } from '../../../src/styles/link.js';

export class TestOuterList extends WebUIElement {
  @observable rows: number[] = [];
}
TestOuterList.define('test-outer-list');
startRuntime({ styles: linkStyles });
