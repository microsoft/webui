// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { ExtDemoBox, TestNativePropertyBindings } from './element.js';

const fixture = '/native-property-bindings/fixture.html';

test('renders SSR defaults, preserves leading newlines and pre-hydration edits, and primes indeterminate', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  await page.route('**/dist/native-property-bindings/element.js', async route => {
    await release.promise;
    await route.continue();
  });
  await page.goto(fixture, { waitUntil: 'commit' });

  const text = page.getByRole('textbox', { name: 'Text' });
  const note = page.getByRole('textbox', { name: 'Note' });
  const done = page.getByRole('checkbox', { name: 'Done' });
  const workRadio = page.getByRole('radio', { name: 'Work' });
  const dynamicChoice = page.getByRole('combobox', { name: 'Dynamic choice' });

  try {
    // SSR defaults are visible before client JS loads, including leading LF in textarea.
    await expect(text).toHaveValue('Initial text');
    await expect(note).toHaveValue('\nInitial note');
    await expect(note).not.toHaveAttribute('value');
    await expect(done).toBeChecked();
    await expect(workRadio).toBeChecked();
    await expect(dynamicChoice).toHaveValue('beta');

    // User edits controls before hydration finishes.
    await text.fill('Pre-hydration text');
    await note.fill('Pre-hydration note');
    await done.uncheck();
    await dynamicChoice.selectOption('alpha');
  } finally {
    release.resolve();
  }
  await page.waitForLoadState('load');
  await expect.poll(() =>
    page.locator('test-native-property-bindings').evaluate(el => el.matches(':defined')),
  ).toBe(true);

  // Hydration preserves pre-hydration user edits on SSR-emitted properties.
  await expect(text).toHaveValue('Pre-hydration text');
  await expect(note).toHaveValue('Pre-hydration note');
  await expect(done).not.toBeChecked();
  await expect(dynamicChoice).toHaveValue('alpha');

  // Client-only :indeterminate and external custom-element :payload prime during hydration.
  await expect(done).toHaveJSProperty('indeterminate', true);
  await expect(page.locator('test-native-property-bindings ext-demo-box'))
    .toHaveJSProperty('payload', { source: 'ssr' });
});

test('reactive updates overwrite dirty live properties in either option-list order and coerce nullish to empty', async ({ page }) => {
  await page.goto(fixture);
  const text = page.getByRole('textbox', { name: 'Text' });
  const note = page.getByRole('textbox', { name: 'Note' });
  const done = page.getByRole('checkbox', { name: 'Done' });
  const friendsRadio = page.getByRole('radio', { name: 'Friends' });
  const dynamicChoice = page.getByRole('combobox', { name: 'Dynamic choice' });
  const revision = page.getByLabel('Revision');

  await text.fill('Dirty user input');
  await note.fill('Dirty user note');
  await done.uncheck();
  await dynamicChoice.selectOption('alpha');

  // Order 1: selected assigned before choices grows.
  await page.getByRole('button', { name: 'Select then add' }).click();
  await expect(revision).toHaveText('1');

  await expect(text).toHaveValue('Reset text');
  await expect(text).toHaveJSProperty('readOnly', true);
  await expect(note).toHaveValue('\nReset note');
  await expect(done).toBeChecked();
  await expect(done).toHaveJSProperty('indeterminate', false);
  await expect(friendsRadio).toBeChecked();
  await expect(dynamicChoice).toHaveValue('gamma');
  await expect(page.locator('test-native-property-bindings ext-demo-box'))
    .toHaveJSProperty('payload', { source: 'updated' });

  // Order 2: choices grows before selected is assigned.
  await page.getByRole('button', { name: 'Add then select' }).click();
  await expect(revision).toHaveText('2');
  await expect(dynamicChoice).toHaveValue('delta');

  await page.getByRole('button', { name: 'Clear text' }).click();
  await expect(revision).toHaveText('3');
  await expect(text).toHaveValue('');
  await expect(note).toHaveValue('');
  await expect(done).not.toBeChecked();
});

test('controlled input and textarea keep caret position while typing', async ({ page }) => {
  await page.goto(fixture);
  const text = page.getByRole('textbox', { name: 'Text' });
  const note = page.getByRole('textbox', { name: 'Note' });

  await text.focus();
  await text.evaluate((el: HTMLInputElement) => el.setSelectionRange(7, 7));
  await page.keyboard.type('!');
  await expect(text).toHaveValue('Initial! text');
  expect(await text.evaluate((el: HTMLInputElement) => el.selectionStart)).toBe(8);

  await note.focus();
  await note.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(8, 8));
  await page.keyboard.type('?');
  await expect(note).toHaveValue('\nInitial? note');
  expect(await note.evaluate((el: HTMLTextAreaElement) => el.selectionStart)).toBe(9);
});

test('client-created component initializes all native live properties and external custom elements', async ({ page }) => {
  await page.goto(fixture);
  const snapshot = await page.evaluate(async () => {
    const el = document.createElement('test-native-property-bindings') as TestNativePropertyBindings;
    el.text = 'Client text';
    el.note = '\nClient saved note';
    el.locked = true;
    el.done = true;
    el.mixed = true;
    el.groups = ['Work', 'Friends'];
    el.selectedGroup = 'Friends';
    el.choices = [
      { value: 'alpha', label: 'Alpha' },
      { value: 'beta', label: 'Beta' },
    ];
    el.selected = 'beta';
    el.payload = { source: 'client' };
    document.body.append(el);
    await el.$whenRendered();

    const root = el.shadowRoot!;
    const text = root.querySelector<HTMLInputElement>('input[type="text"]')!;
    const note = root.querySelector<HTMLTextAreaElement>('textarea')!;
    const done = root.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    const friendsRadio = root.querySelector<HTMLInputElement>('input[type="radio"][value="Friends"]')!;
    const dynamicSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Dynamic choice"]')!;
    const extBox = root.querySelector<ExtDemoBox>('ext-demo-box')!;
    const result = {
      text: text.value,
      readOnly: text.readOnly,
      note: note.value,
      noteAttr: note.getAttribute('value'),
      done: done.checked,
      indeterminate: done.indeterminate,
      friendsChecked: friendsRadio.checked,
      dynamicSelect: dynamicSelect.value,
      extPayload: extBox.payload,
    };
    el.remove();
    return result;
  });

  expect(snapshot).toEqual({
    text: 'Client text',
    readOnly: true,
    note: '\nClient saved note',
    noteAttr: null,
    done: true,
    indeterminate: true,
    friendsChecked: true,
    dynamicSelect: 'beta',
    extPayload: { source: 'client' },
  });
});
