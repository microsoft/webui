// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

startRuntime({ styles: linkStyles });

interface SidebarGroup {
  className: string;
  label: string;
  slug: string;
}

export class TestSidebarRepeat extends WebUIElement {
  @attr page = 'dashboard';
  @attr activeGroup = '';
  @observable groups: SidebarGroup[] = [
    { className: 'nav-item nav-item-group', label: 'work', slug: 'work' },
    { className: 'nav-item nav-item-group', label: 'family', slug: 'family' },
    { className: 'nav-item nav-item-group', label: 'friends', slug: 'friends' },
    { className: 'nav-item nav-item-group', label: 'other', slug: 'other' },
  ];

  syncGroups(): void {
    this.groups = [
      { className: 'nav-item nav-item-group', label: 'work', slug: 'work' },
      { className: 'nav-item nav-item-group', label: 'family', slug: 'family' },
      {
        className: 'nav-item nav-item-group',
        label: 'friends',
        slug: 'friends',
      },
      { className: 'nav-item nav-item-group', label: 'other', slug: 'other' },
    ];
  }
}

TestSidebarRepeat.define('test-sidebar-repeat');
