// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { TestNativePropertyBindings } from './element.js';

const fixture = '/native-property-bindings/fixture.html';

test('renders SSR defaults, preserves pre-hydration edits, and primes client-only properties', async ({ page }) => {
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
  const staticChoice = page.getByRole('combobox', { name: 'Static choice' });
  const indexedChoice = page.getByRole('combobox', { name: 'Indexed choice' });

  try {
    // SSR defaults are visible before client JS loads.
    await expect(text).toHaveValue('Initial text');
    await expect(note).toHaveValue('Initial note');
    await expect(note).not.toHaveAttribute('value');
    await expect(done).toBeChecked();
    await expect(workRadio).toBeChecked();
    await expect(dynamicChoice).toHaveValue('beta');

    // User edits controls before hydration finishes.
    await text.fill('Pre-hydration text');
    await note.fill('Pre-hydration note');
    await done.uncheck();
  } finally {
    release.resolve();
  }
  await page.waitForLoadState('load');
  await expect(page.locator('test-native-property-bindings')).toHaveJSProperty('$ready', true);

  // Hydration preserves pre-hydration user edits on SSR-emitted properties.
  await expect(text).toHaveValue('Pre-hydration text');
  await expect(note).toHaveValue('Pre-hydration note');
  await expect(done).not.toBeChecked();

  // Client-only properties without HTML attributes prime during hydration.
  await expect(done).toHaveJSProperty('indeterminate', true);
  await expect(staticChoice).toHaveValue('three');
  await expect(indexedChoice).toHaveJSProperty('selectedIndex', 1);
});

test('reactive updates overwrite dirty live properties and coerce nullish values to empty', async ({ page }) => {
  await page.goto(fixture);
  const text = page.getByRole('textbox', { name: 'Text' });
  const note = page.getByRole('textbox', { name: 'Note' });
  const done = page.getByRole('checkbox', { name: 'Done' });
  const friendsRadio = page.getByRole('radio', { name: 'Friends' });
  const dynamicChoice = page.getByRole('combobox', { name: 'Dynamic choice' });
  const staticChoice = page.getByRole('combobox', { name: 'Static choice' });
  const indexedChoice = page.getByRole('combobox', { name: 'Indexed choice' });
  const revision = page.getByLabel('Revision');

  await text.fill('Dirty user input');
  await note.fill('Dirty user note');
  await done.uncheck();
  await dynamicChoice.selectOption('alpha');
  await staticChoice.selectOption('one');
  await indexedChoice.selectOption('third');

  await page.getByRole('button', { name: 'Apply model update' }).click();
  await expect(revision).toHaveText('1');

  await expect(text).toHaveValue('Reset text');
  await expect(text).toHaveJSProperty('readOnly', true);
  await expect(note).toHaveValue('Reset note');
  await expect(done).toBeChecked();
  await expect(done).toHaveJSProperty('indeterminate', false);
  await expect(friendsRadio).toBeChecked();
  await expect(dynamicChoice).toHaveValue('gamma');
  await expect(staticChoice).toHaveValue('two');
  await expect(indexedChoice).toHaveJSProperty('selectedIndex', 0);

  await page.getByRole('button', { name: 'Clear text' }).click();
  await expect(revision).toHaveText('2');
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
  await note.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(7, 7));
  await page.keyboard.type('?');
  await expect(note).toHaveValue('Initial? note');
  expect(await note.evaluate((el: HTMLTextAreaElement) => el.selectionStart)).toBe(8);
});

test('client-created component initializes all native live properties', async ({ page }) => {
  await page.goto(fixture);
  const snapshot = await page.evaluate(async () => {
    const el = document.createElement('test-native-property-bindings') as TestNativePropertyBindings;
    el.text = 'Client text';
    el.note = 'Client saved note';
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
    el.staticChoice = 'two';
    el.staticIndex = 2;
    document.body.append(el);
    await el.$whenRendered();

    const root = el.shadowRoot!;
    const text = root.querySelector<HTMLInputElement>('input[type="text"]')!;
    const note = root.querySelector<HTMLTextAreaElement>('textarea')!;
    const done = root.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    const friendsRadio = root.querySelector<HTMLInputElement>('input[type="radio"][value="Friends"]')!;
    const dynamicSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Dynamic choice"]')!;
    const staticSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Static choice"]')!;
    const indexedSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Indexed choice"]')!;
    const result = {
      text: text.value,
      readOnly: text.readOnly,
      note: note.value,
      noteAttr: note.getAttribute('value'),
      done: done.checked,
      indeterminate: done.indeterminate,
      friendsChecked: friendsRadio.checked,
      dynamicSelect: dynamicSelect.value,
      staticSelect: staticSelect.value,
      indexedSelect: indexedSelect.selectedIndex,
    };
    el.remove();
    return result;
  });

  expect(snapshot).toEqual({
    text: 'Client text',
    readOnly: true,
    note: 'Client saved note',
    noteAttr: null,
    done: true,
    indeterminate: true,
    friendsChecked: true,
    dynamicSelect: 'beta',
    staticSelect: 'two',
    indexedSelect: 2,
  });
});
