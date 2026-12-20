// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime({ staticHosts });

export class TestLifecycleChild extends WebUIElement {
  @observable value: string | null | undefined = undefined;
  @observable connectedValue = '';
  @observable fallbackApplied = 'no';
  connectCalls = 0;
  disconnectCalls = 0;

  connectedCallback(): void {
    this.connectCalls += 1;
    super.connectedCallback();
    this.connectedValue = this.value ?? '<unset>';
    if (this.value === null || this.value === undefined) {
      this.value = 'set-by-child';
      this.fallbackApplied = 'yes';
    } else {
      this.fallbackApplied = 'no';
    }
  }

  disconnectedCallback(): void {
    this.disconnectCalls += 1;
    super.disconnectedCallback();
  }
}

export class TestLifecycleParent extends WebUIElement {
  @observable val: string | undefined = undefined;

  setParentValue(value: string): void {
    this.val = value;
  }
}

export class TestLifecycleConditionalParent extends WebUIElement {
  @observable show = false;
  @observable val: string | undefined = undefined;

  showChild(): void {
    this.show = true;
  }
}

export class TestLifecycleRepeatParent extends WebUIElement {
  @observable items: Array<{ id: string; value?: string }> = [];

  setItems(items: Array<{ id: string; value?: string }>): void {
    this.items = items;
  }
}

export class TestLifecycleValueRepeatParent extends WebUIElement {
  @observable values: Array<{ value: string }> = [];

  setValues(values: Array<{ value: string }>): void {
    this.values = values;
  }
}

export class TestLifecycleConditionalRepeatParent extends WebUIElement {
  @observable show = false;
  @observable items: Array<{ id: string; value?: string }> = [];

  showItems(items: Array<{ id: string; value?: string }>): void {
    this.items = items;
    this.show = true;
  }
}

export class TestLifecycleNestedRepeatParent extends WebUIElement {
  @observable groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }> = [];

  setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void {
    this.groups = groups;
  }
}

export class TestLifecyclePositionalNestedRepeatParent extends WebUIElement {
  @observable groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }> = [];

  setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void {
    this.groups = groups;
  }
}

export class TestLifecycleKeyedNestedRepeatParent extends WebUIElement {
  @observable groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }> = [];

  setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void {
    this.groups = groups;
  }
}

type DeepGroup = {
  id: string;
  sections: Array<{
    id: string;
    items: Array<{ id: string; value?: string }>;
  }>;
};

export class TestLifecycleDeepKeyedNestedRepeatParent extends WebUIElement {
  @observable groups: DeepGroup[] = [];

  setGroups(groups: DeepGroup[]): void {
    this.groups = groups;
  }
}

TestLifecycleChild.define('test-lifecycle-child');
TestLifecycleParent.define('test-lifecycle-parent');
TestLifecycleConditionalParent.define('test-lifecycle-conditional-parent');
TestLifecycleRepeatParent.define('test-lifecycle-repeat-parent');
TestLifecycleValueRepeatParent.define('test-lifecycle-value-repeat-parent');
TestLifecycleConditionalRepeatParent.define('test-lifecycle-conditional-repeat-parent');
TestLifecycleNestedRepeatParent.define('test-lifecycle-nested-repeat-parent');
TestLifecyclePositionalNestedRepeatParent.define(
  'test-lifecycle-positional-nested-repeat-parent',
);
TestLifecycleKeyedNestedRepeatParent.define(
  'test-lifecycle-keyed-nested-repeat-parent',
);
TestLifecycleDeepKeyedNestedRepeatParent.define(
  'test-lifecycle-deep-keyed-nested-repeat-parent',
);
