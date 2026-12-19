// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '../../../src/virtual/fixed.js';
import '../../../src/virtual/measured.js';
import '../../../src/virtual/rail.js';
import { WebUIElement, observable } from '../../../src/index.js';
import { startRuntime } from '../../../src/runtime.js';
import { linkStyles } from '../../../src/styles/link.js';

export class TestOuterList extends WebUIElement {
  @observable rows: number[] = [];
  @observable large: number[] = [];
  @observable measured: number[] = [];
  @observable first: number[] = [];
  @observable second: number[] = [];
  @observable measuredRail: number[] = [];
}
TestOuterList.define('test-outer-list');
startRuntime({ styles: linkStyles });
